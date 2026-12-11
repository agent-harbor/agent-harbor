// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Centralized logging utilities for Agent Harbor
//!
//! This crate provides standardized logging initialization and utilities
//! to ensure consistent logging behavior across all Agent Harbor components.

mod file_logging;
pub mod hub_perf;
pub mod logging_config;
mod redacting_writer;

use serde::{Deserialize, Serialize};
use std::io;
use std::path::PathBuf;
use tracing_subscriber::{EnvFilter, Layer as _, layer::SubscriberExt, util::SubscriberInitExt};

pub use file_logging::{
    DEFAULT_MAX_LOG_FILE_SIZE_BYTES, DEFAULT_RETAINED_LOG_FILES, FileLoggingConfig,
    MAX_FILE_SIZE_ENV, RETAINED_FILES_ENV,
};
pub use redacting_writer::{RedactingMakeWriter, RedactingWriter};

// Re-export clap for convenience when using CliLoggingArgs
pub use clap;

// Re-export Level for convenience
pub use tracing::Level;

/// ah-logging's own notice on stderr (an omitted oversized record, a failed
/// write, dropped records, a panic while stderr is reserved): written at once,
/// or kept until the last [`StderrReservation`] ends.
fn report_stderr(arguments: std::fmt::Arguments<'_>) {
    // Formatted before the lock is taken: a panic while it is held would
    // leave the panic hook waiting on it.
    let notice = arguments.to_string();
    {
        let mut state = stderr_state();
        if state.reservations > 0 {
            if state.deferred.len() < MAX_DEFERRED_NOTICES {
                state.deferred.push(notice);
            } else {
                state.omitted += 1;
            }
            return;
        }
    }
    write_stderr_line(&notice);
}

fn write_stderr_line(text: &str) {
    use std::io::Write as _;

    let mut stderr = io::stderr().lock();
    let _ = stderr.write_all(text.as_bytes());
    let _ = stderr.write_all(b"\n");
}

/// Notices kept while stderr is reserved; any beyond these are counted.
const MAX_DEFERRED_NOTICES: usize = 64;

struct StderrState {
    reservations: usize,
    deferred: Vec<String>,
    omitted: usize,
}

static STDERR_STATE: std::sync::Mutex<StderrState> = std::sync::Mutex::new(StderrState {
    reservations: 0,
    deferred: Vec::new(),
    omitted: 0,
});

fn stderr_state() -> std::sync::MutexGuard<'static, StderrState> {
    STDERR_STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Reserve this process's stderr for a terminal another program draws on,
/// until the returned value is dropped.
///
/// A process that hands its own stdio to a child with a TUI (the capture
/// wrapper `llm-api-proxy raw-tls-mitm-launch --inherit-child-stdio` and the
/// agent it starts) must not write over that TUI. While a reservation is held,
/// ah-logging writes nothing to stderr: its own notices (an omitted oversized
/// record, a failed write, dropped records) are kept, and the panic hook of
/// [`install_panic_hook`] keeps a short notice in place of the standard
/// library's message. When the last reservation ends, the kept notices are
/// written, in order (specs/Logging-Guidelines.md § "A terminal another
/// program draws on"). Records go to the log file as always.
/// A process told to stop ends its reservation with
/// [`StderrReservation::end_into_log_file`] instead, and one that a stop
/// signal is about to end writes the kept notices with
/// [`write_kept_notices_to_log_file`]: both send them to the log file.
pub fn reserve_stderr() -> StderrReservation {
    stderr_state().reservations += 1;
    StderrReservation { _private: () }
}

/// Whether some [`StderrReservation`] is held.
pub fn stderr_is_reserved() -> bool {
    stderr_state().reservations > 0
}

/// A reservation of stderr ([`reserve_stderr`]); dropping it ends it.
#[must_use = "dropping the reservation ends it at once"]
#[derive(Debug)]
pub struct StderrReservation {
    _private: (),
}

impl Drop for StderrReservation {
    fn drop(&mut self) {
        let (deferred, omitted) = {
            let mut state = stderr_state();
            state.reservations = state.reservations.saturating_sub(1);
            if state.reservations > 0 {
                return;
            }
            take_deferred_notices(&mut state)
        };
        write_deferred_notices(deferred, omitted);
    }
}

impl StderrReservation {
    /// End this reservation because the process was told to stop (`SIGTERM`,
    /// `SIGINT`, `SIGHUP`): the terminal is being shut down or interrupted,
    /// so when this is the last reservation, the kept notices go to the log
    /// file ([`write_kept_notices_to_log_file`]) rather than to stderr.
    pub fn end_into_log_file(self) {
        let last = {
            let mut state = stderr_state();
            state.reservations = state.reservations.saturating_sub(1);
            state.reservations == 0
        };
        // Ended above; dropping it would end it a second time.
        std::mem::forget(self);
        if last {
            write_kept_notices_to_log_file();
        }
    }
}

/// Write every record still queued for the background log writer before
/// the process ends with [`std::process::exit`], which runs no destructors,
/// so the [`LoggingGuard`] would never flush them: a record logged just
/// before such an exit (a refusal to start, say) is otherwise lost. Bounded
/// like the panic record's write. Never call it from a signal handler.
pub fn flush_before_exit() {
    flush_log_queue();
}

/// Write the notices kept while stderr is reserved to the log file now,
/// whether or not a reservation is still held: for a process that a stop
/// signal is about to end, whose reservation therefore never ends
/// (specs/Logging-Guidelines.md  "A terminal another program draws on").
///
/// Each notice becomes one WARN record of target `ah_logging` in the log's
/// own format, written synchronously like the panic record ([`record_panic`]),
/// so that the process may end right after. The records still queued for the
/// background log writer are written first ([`flush_log_queue`]), so the
/// notices follow every record logged before this call, and a notice the
/// writer produces on the way (an omitted oversized record) is among them. A
/// process without a log file writes them to stderr, as the end of the
/// reservation would.
///
/// Waits for the log writer, so never call it from a signal handler: a
/// handler wakes an ordinary thread that calls it, as
/// `llm_api_proxy::terminal_reservation::KeptNoticesOnStop` does.
pub fn write_kept_notices_to_log_file() {
    flush_log_queue();
    let (deferred, omitted) = take_deferred_notices(&mut stderr_state());
    if deferred.is_empty() && omitted == 0 {
        return;
    }
    let Some(path) = CURRENT_LOG_FILE_PATH.get() else {
        write_deferred_notices(deferred, omitted);
        return;
    };
    let mut notices = deferred;
    if omitted != 0 {
        notices.push(dropped_notices_notice(omitted));
    }
    let timestamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    write_record_now(path.clone(), move |format| {
        notices.iter().map(|notice| notice_record(format, &timestamp, notice)).collect()
    });
}

fn take_deferred_notices(state: &mut StderrState) -> (Vec<String>, usize) {
    (
        std::mem::take(&mut state.deferred),
        std::mem::take(&mut state.omitted),
    )
}

fn write_deferred_notices(deferred: Vec<String>, omitted: usize) {
    for notice in deferred {
        write_stderr_line(&notice);
    }
    if omitted != 0 {
        write_stderr_line(&dropped_notices_notice(omitted));
    }
}

fn dropped_notices_notice(omitted: usize) -> String {
    format!("ah-logging: {omitted} more notices were dropped while stderr was reserved")
}

/// Install the panic hook of a process that logs to a file: the panic is
/// recorded in the log file ([`record_panic`]), and the standard library's
/// message follows on stderr. While stderr is reserved ([`reserve_stderr`]),
/// a short notice naming the thread, the location and the log file takes the
/// message's place and waits for the reservation to end; when panics abort
/// the process (`panic = "abort"`, as in release builds), the reservation will
/// never end, so the kept notices and this one are written at once.
pub fn install_panic_hook() {
    install_panic_hook_ending_the_process(cfg!(panic = "abort"));
}

/// [`install_panic_hook`], for a process that a panic ends (`process_ends`)
/// or one in which it unwinds.
fn install_panic_hook_ending_the_process(process_ends: bool) {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        record_panic(info);
        if !stderr_is_reserved() {
            default_hook(info);
            return;
        }
        let thread = std::thread::current();
        let location = info
            .location()
            .map(|location| format!("{}:{}", location.file(), location.line()))
            .unwrap_or_else(|| "unknown".to_string());
        let log = CURRENT_LOG_FILE_PATH
            .get()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "no log file".to_string());
        report_stderr(format_args!(
            "thread '{}' panicked at {location} while stderr was reserved; the panic is \
             recorded in {log}",
            thread.name().unwrap_or("unnamed")
        ));
        if process_ends {
            // The abort that follows the hook ends the reservation's holder
            // and, with it, the agent (`PR_SET_PDEATHSIG` on Linux): this is
            // the last chance to say where the panic is.
            let (deferred, omitted) = take_deferred_notices(&mut stderr_state());
            write_deferred_notices(deferred, omitted);
        }
    }));
}

/// Output format for log messages
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    /// Human-readable plaintext format
    #[default]
    Plaintext,
    /// Structured JSON format
    Json,
}

impl std::fmt::Display for LogFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LogFormat::Plaintext => write!(f, "plaintext"),
            LogFormat::Json => write!(f, "json"),
        }
    }
}

impl std::str::FromStr for LogFormat {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "plaintext" => Ok(LogFormat::Plaintext),
            "json" => Ok(LogFormat::Json),
            _ => Err(format!(
                "Invalid log format: {}. Use 'plaintext' or 'json'",
                s
            )),
        }
    }
}

/// Guard for a configured logging subscriber.
///
/// Keep this value alive until logging is finished. Dropping a file-backed
/// guard drains and flushes the nonblocking worker. Code that calls `exec()` or
/// `process::exit()` must drop the guard first because Rust destructors do not
/// run across those process boundaries.
#[must_use = "dropping the logging guard stops and flushes file logging"]
#[derive(Debug)]
pub struct LoggingGuard {
    worker: Option<tracing_appender::non_blocking::WorkerGuard>,
    dropped_lines: Option<tracing_appender::non_blocking::ErrorCounter>,
}

impl LoggingGuard {
    fn synchronous() -> Self {
        Self {
            worker: None,
            dropped_lines: None,
        }
    }

    fn file(
        worker: tracing_appender::non_blocking::WorkerGuard,
        dropped_lines: tracing_appender::non_blocking::ErrorCounter,
    ) -> Self {
        Self {
            worker: Some(worker),
            dropped_lines: Some(dropped_lines),
        }
    }

    /// Returns whether this guard owns a file-logging worker.
    pub fn is_file_backed(&self) -> bool {
        self.worker.is_some()
    }
}

impl Drop for LoggingGuard {
    fn drop(&mut self) {
        if self.worker.is_some() {
            // Nothing reads the queue from here on: a flush would only wait
            // out its deadline.
            LOG_WRITER_STOPPED.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        // Drain the worker before reading the final queue-overflow count.
        drop(self.worker.take());
        if let Some(dropped_lines) = &self.dropped_lines {
            let count = dropped_lines.dropped_lines();
            if count != 0 {
                report_stderr(format_args!(
                    "ah-logging: dropped {count} log records because the queue was full"
                ));
            }
        }
    }
}

/// CLI log level enum for clap integration
///
/// This enum provides a standardized way to specify log levels via command-line arguments.
/// It integrates with clap's ValueEnum for automatic help text and validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CliLogLevel {
    /// Only error conditions
    Error,
    /// Errors and warnings
    Warn,
    /// Errors, warnings, and informational messages
    #[default]
    Info,
    /// All above plus debug information
    Debug,
    /// All above plus detailed tracing
    Trace,
}

impl From<CliLogLevel> for Level {
    fn from(level: CliLogLevel) -> Self {
        match level {
            CliLogLevel::Error => Level::ERROR,
            CliLogLevel::Warn => Level::WARN,
            CliLogLevel::Info => Level::INFO,
            CliLogLevel::Debug => Level::DEBUG,
            CliLogLevel::Trace => Level::TRACE,
        }
    }
}

impl std::fmt::Display for CliLogLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CliLogLevel::Error => write!(f, "error"),
            CliLogLevel::Warn => write!(f, "warn"),
            CliLogLevel::Info => write!(f, "info"),
            CliLogLevel::Debug => write!(f, "debug"),
            CliLogLevel::Trace => write!(f, "trace"),
        }
    }
}

/// Standardized CLI logging arguments for clap integration
///
/// This struct provides logging-related command-line arguments that follow the Agent Harbor
/// logging policy. Use this with `#[command(flatten)]` in your clap structs for consistent
/// logging CLI across all binaries.
///
/// TUI binaries automatically log to file. Other binaries log to console by default,
/// but log to file when --log-file or --log-dir is specified.
#[derive(Clone, Debug, Default, clap::Args, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct CliLoggingArgs {
    /// Log verbosity level
    #[arg(long, value_enum, help = "Log verbosity level (default: info)")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_level: Option<CliLogLevel>,

    /// Log output format
    #[arg(long, value_enum, help = "Log output format (default: plaintext)")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_format: Option<LogFormat>,

    /// Directory for log files
    #[arg(long, help = "Directory for log files (default: platform specific)")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_dir: Option<String>,

    /// Log filename
    #[arg(long, help = "Log filename")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_file: Option<String>,
}

impl CliLoggingArgs {
    /// Initialize logging based on the parsed CLI arguments
    ///
    /// This method automatically determines whether to log to console or file based on:
    /// - TUI binaries: Always log to file
    /// - Other binaries: Log to console, unless file options (--log-file or --log-dir) are provided
    ///
    /// # Arguments
    /// * `component` - The component name (e.g., "ah-cli", "ah-core")
    /// * `is_tui` - Whether this is a TUI application (always logs to file)
    ///
    /// # Examples
    /// ```rust
    /// use ah_logging::CliLoggingArgs;
    /// use clap::Parser;
    ///
    /// #[derive(Parser)]
    /// struct Args {
    ///     #[command(flatten)]
    ///     logging: CliLoggingArgs,
    /// }
    ///
    /// fn main() -> anyhow::Result<()> {
    ///     let args = Args::parse();
    ///     // For TUI apps: always log to file
    ///     let _logging_guard = args.logging.init("my-tui", true)?;
    ///     Ok(())
    /// }
    /// ```
    ///
    /// ```rust
    /// use ah_logging::CliLoggingArgs;
    /// use clap::Parser;
    ///
    /// #[derive(Parser)]
    /// struct Args {
    ///     #[command(flatten)]
    ///     logging: CliLoggingArgs,
    /// }
    ///
    /// fn main() -> anyhow::Result<()> {
    ///     let args = Args::parse();
    ///     // For CLI tools: console by default, file when --log-file/--log-dir specified
    ///     let _logging_guard = args.logging.init("my-cli", false)?;
    ///     Ok(())
    /// }
    /// ```
    pub fn init(self, component: &str, is_tui: bool) -> anyhow::Result<LoggingGuard> {
        self.init_with_default_level(component, is_tui, CliLogLevel::Info)
    }

    pub fn init_with_default_level(
        self,
        component: &str,
        is_tui: bool,
        default_level: CliLogLevel,
    ) -> anyhow::Result<LoggingGuard> {
        let level = self.log_level.unwrap_or(default_level).into();

        // Determine if we should log to file.
        let should_log_to_file = self.should_log_to_file(is_tui);

        if should_log_to_file {
            // File logging
            let log_path = self.resolve_log_path(component);
            init_to_file(
                component,
                level,
                self.log_format.unwrap_or(LogFormat::Plaintext),
                &log_path,
                None,
            )
        } else {
            // Console logging
            init(
                component,
                level,
                self.log_format.unwrap_or(LogFormat::Plaintext),
            )?;
            Ok(LoggingGuard::synchronous())
        }
    }

    /// Resolve the complete log file path based on CLI arguments
    ///
    /// Follows the Agent Harbor policy for log path resolution:
    /// 1. If `log_file` contains absolute path, use it directly
    /// 2. If `log_file` contains relative path with directory, append to `log_dir`
    /// 3. If `log_file` is just a filename, combine with `log_dir`
    /// 4. If no custom path specified, use platform standard location
    pub fn resolve_log_path(&self, component: &str) -> std::path::PathBuf {
        if let Some(log_file) = &self.log_file {
            let log_file_path = std::path::Path::new(log_file);

            // If log_file contains a directory component
            if let Some(parent) = log_file_path.parent() {
                if parent.is_absolute() {
                    // If both log_file has absolute path and log_dir is set, use log_file's directory
                    log_file_path.to_path_buf()
                } else {
                    // log_file has relative directory component, append to log_dir
                    if let Some(log_dir) = &self.log_dir {
                        std::path::Path::new(log_dir).join(log_file_path)
                    } else {
                        log_file_path.to_path_buf()
                    }
                }
            } else {
                // log_file is just a filename, combine with log_dir
                if let Some(log_dir) = &self.log_dir {
                    std::path::Path::new(log_dir).join(log_file)
                } else {
                    get_standard_log_path_for_component(component)
                }
            }
        } else {
            // No log_file specified, use default based on log_dir
            if let Some(log_dir) = &self.log_dir {
                std::path::Path::new(log_dir).join(format!("{}.log", component))
            } else {
                get_standard_log_path_for_component(component)
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.log_level.is_none()
            && self.log_format.is_none()
            && self.log_dir.is_none()
            && self.log_file.is_none()
    }

    /// Takes the logging flags out of a command line for a binary that parses
    /// the rest of it by hand.
    ///
    /// Every binary takes `--log-level`, `--log-format`, `--log-dir` and
    /// `--log-file` (specs/Logging-Guidelines.md § "Implementation
    /// Requirements"). A binary whose own parser is not clap cannot flatten
    /// this struct, so it calls this first and hands the rest to its parser.
    /// The flags are taken from anywhere before a `--` terminator, in either
    /// the `--flag value` or the `--flag=value` spelling. Clap parses them, so
    /// they are validated, and errors are worded, exactly as for a binary that
    /// flattens the struct. The other arguments come back in their order,
    /// program name first.
    ///
    /// # Errors
    ///
    /// Returns clap's error for an unknown level or format, a repeated flag or
    /// a flag without its value. [`clap::Error::exit`] prints it and exits
    /// with clap's usage status.
    pub fn split_from<I, T>(args: I) -> Result<(Self, Vec<String>), clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<String>,
    {
        use clap::Parser as _;

        /// The logging flags alone, so that they parse as they would when
        /// flattened into the binary's own clap struct.
        #[derive(clap::Parser)]
        struct LoggingOnly {
            #[command(flatten)]
            logging: CliLoggingArgs,
        }

        const FLAGS: [&str; 4] = ["--log-level", "--log-format", "--log-dir", "--log-file"];

        let mut args = args.into_iter().map(Into::into);
        let mut logging = Vec::new();
        let mut rest = Vec::new();
        // Clap reads the first argument as the program name, as the binary's
        // own parser does.
        if let Some(program) = args.next() {
            logging.push(program.clone());
            rest.push(program);
        }
        while let Some(arg) = args.next() {
            if arg == "--" {
                rest.push(arg);
                rest.extend(args.by_ref());
                break;
            }
            let name = arg.split_once('=').map_or(arg.as_str(), |(name, _)| name);
            if !FLAGS.contains(&name) {
                rest.push(arg);
                continue;
            }
            let value_follows = name.len() == arg.len();
            logging.push(arg);
            if value_follows {
                // A missing value is left for clap to report.
                logging.extend(args.next());
            }
        }
        let parsed = LoggingOnly::try_parse_from(logging)?;
        Ok((parsed.logging, rest))
    }

    fn should_log_to_file(&self, is_tui: bool) -> bool {
        is_tui
            || self.log_file.is_some()
            || self.log_dir.is_some()
            || std::env::var_os(AH_LOG_FILE_ENV).is_some()
    }
}

/// Environment variable to override the log file path.
///
/// When set, this overrides the standard path discovery in `get_standard_log_path_for_component()`.
/// This is critical for maintaining consistent logging across `exec()` boundaries when HOME
/// is changed for the child process (e.g., ACP agent launch sets a session-specific HOME).
///
/// The parent process should set this env var before exec()ing to ensure the child process
/// logs to the same file.
pub const AH_LOG_FILE_ENV: &str = "AH_LOG_FILE";

use std::sync::OnceLock;

/// Global storage for the current log file path.
///
/// This is set when logging is initialized to a file, allowing the path to be retrieved
/// later (e.g., to pass to child processes via `AH_LOG_FILE` environment variable).
static CURRENT_LOG_FILE_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Get the current log file path, if logging was initialized to a file.
///
/// Returns `Some(path)` if logging was initialized via `init_to_file()` or if
/// `AH_LOG_FILE` environment variable was set. Returns `None` if logging to stdout/stderr.
///
/// This is useful for preserving the log file path across `exec()` boundaries when
/// the child process may have a different HOME directory.
pub fn get_current_log_file_path() -> Option<PathBuf> {
    // First check if we stored the path during init
    if let Some(path) = CURRENT_LOG_FILE_PATH.get() {
        return Some(path.clone());
    }
    // Fall back to checking the environment variable
    std::env::var(AH_LOG_FILE_ENV).ok().map(PathBuf::from)
}

/// Get the standard log file path for a specific component
///
/// Similar to `get_standard_log_path()` but includes the component name in the filename.
///
/// ## Environment Variable Override
///
/// If `AH_LOG_FILE` environment variable is set, that path is used directly instead of
/// computing based on the current HOME directory. This is critical for maintaining
/// consistent logging when a parent process changes HOME for a child process before exec().
///
/// ## Example
/// ```rust
/// // Parent process can set this before exec to ensure child uses the same log file:
/// std::env::set_var("AH_LOG_FILE", "/path/to/parent.log");
/// // ... exec() into child ...
/// // Child will log to /path/to/parent.log regardless of its HOME setting
/// ```
pub fn get_standard_log_path_for_component(component: &str) -> std::path::PathBuf {
    // Check for environment variable override first.
    // This ensures exec'd processes use the same log file even if HOME was changed.
    if let Ok(override_path) = std::env::var(AH_LOG_FILE_ENV) {
        return std::path::PathBuf::from(override_path);
    }

    let base_path = get_standard_log_path();
    let parent = base_path.parent().unwrap_or(std::path::Path::new("/tmp"));
    parent.join(component_log_file_name(
        component,
        std::env::var_os("AH_INSTANCE_NAME"),
    ))
}

/// The file name of `component`'s log: `<component>.log`, or
/// `<component>-<instance>.log` under a named instance.
///
/// When running under a named instance (e.g. `ah tui --name dev`), the
/// `AH_INSTANCE_NAME` env var is set. The instance name is appended to the log
/// filename so multiple dashboards don't clobber each other's logs.
fn component_log_file_name(component: &str, instance: Option<std::ffi::OsString>) -> String {
    match instance.as_deref().and_then(std::ffi::OsStr::to_str) {
        Some(name) if !name.is_empty() => format!("{component}-{name}.log"),
        _ => format!("{component}.log"),
    }
}

/// The log file of the per-user daemon an `ah` command auto-starts, and of a
/// hot-upgrade successor that replaces it: the `--log-file` every spawner
/// passes (`specs/Logging-Guidelines.md` § "Daemon log location").
///
/// - `AH_LOG_FILE`, when set, as for every component
///   ([`get_standard_log_path_for_component`]);
/// - else, when `AH_HOME` names a state root of its own, `daemon.log` in it,
///   beside the daemon's `daemon.sqlite`, `server.pid` and `daemon.sock`
///   (`ah_domain_types::ah_state_base_dir` and the paths derived from it). A
///   daemon isolated by `AH_HOME` thus never writes the user's own
///   `daemon.log`, which is what lets the test-harness guard
///   (`ah_server::primary_state_guard`) accept a test daemon that has only
///   been given an `AH_HOME`;
/// - else the standard location ([`get_standard_log_path_for_component`]),
///   in dev mode the worktree's namespace.
pub fn daemon_log_path() -> PathBuf {
    daemon_log_path_with(
        |key| std::env::var_os(key),
        || get_standard_log_path_for_component("daemon"),
    )
}

/// [`daemon_log_path`] with an injected environment and standard location.
///
/// A relative `AH_HOME` is made absolute against the current directory: the
/// spawner opens the file as the daemon's stderr and the daemon opens it again
/// as its log, and the two must name the same file whatever the daemon's
/// working directory.
pub fn daemon_log_path_with(
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
    standard: impl FnOnce() -> PathBuf,
) -> PathBuf {
    if env(AH_LOG_FILE_ENV).is_none() {
        if let Some(ah_home) = env("AH_HOME").filter(|value| !value.is_empty()) {
            let ah_home = PathBuf::from(ah_home);
            let ah_home = std::path::absolute(&ah_home).unwrap_or(ah_home);
            return ah_home.join(component_log_file_name("daemon", env("AH_INSTANCE_NAME")));
        }
    }
    standard()
}

/// Get the standard log file path for the current OS
///
/// This function provides platform-specific log file paths:
/// - Windows: %APPDATA%\agent-harbor\agent-harbor.log
/// - macOS: ~/Library/Logs/agent-harbor.log
/// - Linux: ${XDG_DATA_HOME:-~/.local/share}/agent-harbor/agent-harbor.log
/// - Other: ~/agent-harbor.log (fallback)
///
/// In dev mode (a `dev` build with `AH_DEV_MODE=1` inside a git worktree)
/// the file moves into the worktree's own directory, named by the same
/// `{dirname}-{hash}` component that isolates its state
/// ([`ah_domain_types::get_worktree_suffix`], [`log_dir_for`]). Every
/// component log lives beside this file
/// ([`get_standard_log_path_for_component`]), so a worktree's daemon never
/// writes the user's own daemon's `daemon.log`.
///
/// # Returns
/// A PathBuf containing the appropriate log file path for the current platform
///
/// # Example
/// ```rust
/// use ah_logging::get_standard_log_path;
/// use ah_logging::{init_to_file, Level, LogFormat};
///
/// fn main() -> anyhow::Result<()> {
///     let log_path = get_standard_log_path();
///     let _logging_guard =
///         init_to_file("my-app", Level::INFO, LogFormat::Plaintext, &log_path, None)?;
///     Ok(())
/// }
/// ```
pub fn get_standard_log_path() -> PathBuf {
    let primary =
        primary_log_dir_with(|key| std::env::var_os(key)).unwrap_or_else(fallback_primary_log_dir);
    log_dir_for(&primary, ah_domain_types::get_worktree_suffix().as_deref())
        .join("agent-harbor.log")
}

/// The directory the user's own (production) Agent Harbor writes its logs
/// to, resolved from an injected environment; `None` when the variable the
/// platform's location derives from is unset or empty.
///
/// - Linux: `${XDG_DATA_HOME:-$HOME/.local/share}/agent-harbor` (an
///   `XDG_DATA_HOME` that is not absolute is ignored, as `dirs::data_dir`
///   does);
/// - macOS: `$HOME/Library/Logs`;
/// - Windows: `%APPDATA%\agent-harbor`;
/// - elsewhere: `$HOME`.
///
/// The daemon's default log is `daemon.log` here. The test-harness guard on a
/// daemon's log (`ah_server::primary_state_guard`) refuses a test daemon whose
/// log file lies directly in this directory.
pub fn primary_log_dir_with(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    let non_empty = |key: &str| env(key).filter(|value| !value.is_empty()).map(PathBuf::from);
    #[cfg(target_os = "windows")]
    {
        non_empty("APPDATA").map(|appdata| appdata.join("agent-harbor"))
    }
    #[cfg(target_os = "macos")]
    {
        non_empty("HOME").map(|home| home.join("Library").join("Logs"))
    }
    #[cfg(target_os = "linux")]
    {
        non_empty("XDG_DATA_HOME")
            .filter(|data| data.is_absolute())
            .or_else(|| non_empty("HOME").map(|home| home.join(".local").join("share")))
            .map(|data| data.join("agent-harbor"))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        non_empty("HOME")
    }
}

/// [`primary_log_dir_with`] when the environment names no location: the
/// platform directory `dirs` finds without it, else a temporary directory.
fn fallback_primary_log_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        // `dirs::data_dir()` calls SHGetKnownFolderPath, which can fail when
        // USERPROFILE is overridden (sandboxed agent subprocesses run with an
        // isolated session-home); `APPDATA` is preferred above for that reason.
        dirs::data_dir().unwrap_or_else(std::env::temp_dir).join("agent-harbor")
    }
    #[cfg(target_os = "macos")]
    {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("Library")
            .join("Logs")
    }
    #[cfg(target_os = "linux")]
    {
        dirs::data_dir()
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp")))
            .join("agent-harbor")
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp"))
    }
}

/// The log directory for a worktree namespace: `primary` itself without one;
/// with one, the namespace below Agent Harbor's own directory of `primary`.
/// That is `<primary>/<suffix>` where `primary` is already Agent Harbor's
/// (Linux, Windows), and `<primary>/agent-harbor/<suffix>` on macOS, whose
/// `~/Library/Logs` is shared with every other program — the directory the
/// `ah-fs-snapshots-daemon` of the same worktree logs to
/// (`ah_domain_types::workspace::DaemonPaths::log_dir`).
pub fn log_dir_for(primary: &std::path::Path, worktree_suffix: Option<&str>) -> PathBuf {
    match worktree_suffix.filter(|suffix| !suffix.is_empty()) {
        None => primary.to_path_buf(),
        Some(suffix) if cfg!(target_os = "macos") => primary.join("agent-harbor").join(suffix),
        Some(suffix) => primary.join(suffix),
    }
}

/// Initialize logging with the specified component name, default level, and format
///
/// # Arguments
/// * `component` - The component name (e.g., "ah-cli", "ah-core")
/// * `default_level` - Default log level when RUST_LOG is not set
/// * `format` - Output format for log messages
///
/// # Example
/// ```rust
/// use ah_logging::{init, Level, LogFormat};
///
/// fn main() -> anyhow::Result<()> {
///     init("ah-cli", Level::INFO, LogFormat::Plaintext)?;
///     tracing::info!("Application started");
///     Ok(())
/// }
/// ```
pub fn init(component: &str, default_level: Level, format: LogFormat) -> anyhow::Result<()> {
    init_with_writer(component, default_level, format, io::stderr)
}

/// Initialize logging with default plaintext format
///
/// # Arguments
/// * `component` - The component name (e.g., "ah-cli", "ah-core")
/// * `default_level` - Default log level when RUST_LOG is not set
///
/// # Example
/// ```rust
/// use ah_logging::{init_plaintext, Level};
///
/// fn main() -> anyhow::Result<()> {
///     init_plaintext("ah-cli", Level::INFO)?;
///     tracing::info!("Application started");
///     Ok(())
/// }
/// ```
pub fn init_plaintext(component: &str, default_level: Level) -> anyhow::Result<()> {
    init(component, default_level, LogFormat::Plaintext)
}

/// Initialize bounded logging to a private file using the default policy,
/// with [`MAX_FILE_SIZE_ENV`] and [`RETAINED_FILES_ENV`] applied
/// ([`FileLoggingConfig::from_env`]).
///
/// # Arguments
/// * `component` - The component name (e.g., "ah-cli", "ah-core")
/// * `default_level` - Default log level when RUST_LOG is not set
/// * `format` - Output format for log messages
/// * `log_path` - Path to the log file
/// * `_legacy_mode` - Retained for source compatibility; regular log files are
///   always `0600` on Unix
///
/// # Example
/// ```rust
/// use ah_logging::{init_to_file, Level, LogFormat};
/// use std::path::Path;
///
/// fn main() -> anyhow::Result<()> {
///     let log_path = Path::new("agent-harbor.log");
///     let _logging_guard =
///         init_to_file("ah-cli", Level::INFO, LogFormat::Json, log_path, None)?;
///     tracing::info!("Application started");
///     Ok(())
/// }
/// ```
pub fn init_to_file(
    component: &str,
    default_level: Level,
    format: LogFormat,
    log_path: &std::path::Path,
    _legacy_mode: Option<u32>,
) -> anyhow::Result<LoggingGuard> {
    init_to_file_with_config(
        component,
        default_level,
        format,
        log_path,
        FileLoggingConfig::from_env(),
    )
}

/// Initialize bounded, nonblocking logging with an explicit file policy.
///
/// The active file and numbered rotations are forced to `0600` on Unix.
/// Writers in cooperating processes serialize rotation through a private lock
/// file and reopen the active path under that lock, preventing stale handles
/// from appending to a file another process has rotated.
pub fn init_to_file_with_config(
    component: &str,
    default_level: Level,
    format: LogFormat,
    log_path: &std::path::Path,
    config: FileLoggingConfig,
) -> anyhow::Result<LoggingGuard> {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(default_env_filter_directive(default_level, component)));
    init_to_file_with_filter(filter, format, log_path, config)
}

/// [`init_to_file_with_config`] for a process that builds its own filter
/// (`llm-api-proxy`, whose default directives and credential-bearing target
/// caps are its own): the same bounded, private, redacted file writer, and the
/// same guard to keep alive.
pub fn init_to_file_with_filter(
    filter: EnvFilter,
    format: LogFormat,
    log_path: &std::path::Path,
    config: FileLoggingConfig,
) -> anyhow::Result<LoggingGuard> {
    let writer = FlushMarkingWriter {
        inner: file_logging::SecureFileWriter::new(log_path, config, format)?,
    };
    let (nonblocking, worker) = tracing_appender::non_blocking::NonBlockingBuilder::default()
        .buffered_lines_limit(8_192)
        .lossy(true)
        .thread_name(LOG_WRITER_THREAD)
        .finish(writer);
    let dropped_lines = nonblocking.error_counter();
    let queue = nonblocking.clone();

    init_with_filter_and_writer(filter, format, nonblocking, true)?;

    // Store the path only after all fallible initialization has succeeded.
    let canonical_path = if log_path.is_absolute() {
        log_path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(log_path))
            .unwrap_or_else(|_| log_path.to_path_buf())
    };
    let _ = CURRENT_LOG_FILE_SETUP.set((format, config));
    let _ = CURRENT_LOG_FILE_PATH.set(canonical_path);
    let _ = LOG_QUEUE.set(queue);
    Ok(LoggingGuard::file(worker, dropped_lines))
}

/// Initialize logging to the standard platform-specific log file
///
/// # Arguments
/// * `component` - The component name (e.g., "ah-cli", "ah-core")
/// * `default_level` - Default log level when RUST_LOG is not set
/// * `format` - Output format for log messages
///
/// # Example
/// ```rust
/// use ah_logging::{init_to_standard_file, Level, LogFormat};
///
/// fn main() -> anyhow::Result<()> {
///     let _logging_guard =
///         init_to_standard_file("ah-cli", Level::INFO, LogFormat::Plaintext)?;
///     tracing::info!("Application started");
///     Ok(())
/// }
/// ```
pub fn init_to_standard_file(
    component: &str,
    default_level: Level,
    format: LogFormat,
) -> anyhow::Result<LoggingGuard> {
    let log_path = get_standard_log_path();
    init_to_file(component, default_level, format, &log_path, None)
}

/// Initialize logging with a custom writer
///
/// # Arguments
/// * `component` - The component name (e.g., "ah-cli", "ah-core")
/// * `default_level` - Default log level when RUST_LOG is not set
/// * `format` - Output format for log messages
/// * `writer` - Where to write log output
pub fn init_with_writer<W>(
    component: &str,
    default_level: Level,
    format: LogFormat,
    writer: W,
) -> anyhow::Result<()>
where
    W: for<'writer> tracing_subscriber::fmt::MakeWriter<'writer> + Send + Sync + 'static,
{
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(default_env_filter_directive(default_level, component)));
    init_with_filter_and_writer(filter, format, writer, false)
}

/// Install the subscriber: `writer` gets what `filter` enables. Beside it,
/// every subscriber records `sqlx`'s pool acquisitions as metrics
/// ([`hub_perf::pool_acquire_layer`]), and one whose `writer` is a file also
/// copies the hub's performance lines to stderr when the process asks for it
/// (`perf_to_stderr`, [`hub_perf::copy_perf_lines_to_stderr`]). The filters
/// are per layer, so neither addition changes what `writer` receives.
fn init_with_filter_and_writer<W>(
    filter: EnvFilter,
    format: LogFormat,
    writer: W,
    perf_to_stderr: bool,
) -> anyhow::Result<()>
where
    W: for<'writer> tracing_subscriber::fmt::MakeWriter<'writer> + Send + Sync + 'static,
{
    // Every record is scrubbed of credentials on its way to the writer
    // (specs/Fleet-Observability.md FOBS-AREQ4), so error text another
    // process sent cannot leak a token whichever call site logs it.
    let writer = RedactingMakeWriter::new(writer);
    let perf_filter = tracing_subscriber::filter::filter_fn(hub_perf::perf_to_stderr_enabled);
    let perf_writer = RedactingMakeWriter::new(hub_perf::PerfStderr);

    match format {
        LogFormat::Json => {
            let layer = tracing_subscriber::fmt::layer().with_writer(writer).json();
            #[cfg(debug_assertions)]
            let layer = layer.with_file(true).with_line_number(true);
            let perf = perf_to_stderr.then(|| {
                tracing_subscriber::fmt::layer()
                    .with_writer(perf_writer)
                    .json()
                    .with_filter(perf_filter)
            });

            tracing_subscriber::registry()
                .with(layer.with_filter(filter))
                .with(perf)
                .with(hub_perf::pool_acquire_layer())
                .try_init()?;
        }
        LogFormat::Plaintext => {
            let layer = tracing_subscriber::fmt::layer().with_writer(writer);
            #[cfg(debug_assertions)]
            let layer = layer.with_file(true).with_line_number(true);
            let perf = perf_to_stderr.then(|| {
                tracing_subscriber::fmt::layer()
                    .with_writer(perf_writer)
                    .with_ansi(false)
                    .with_filter(perf_filter)
            });

            tracing_subscriber::registry()
                .with(layer.with_filter(filter))
                .with(perf)
                .with(hub_perf::pool_acquire_layer())
                .try_init()?;
        }
    }

    Ok(())
}

/// Build the default `EnvFilter` directive used when `RUST_LOG` is unset.
///
/// We pin a list of well-known noisy third-party crates to INFO regardless
/// of the global default level so a debug build of the CLI doesn't dump
/// hyper/reqwest connection internals or sqlx query plans onto stderr when
/// the user runs short commands like `ah session list`. Users who actually
/// want DEBUG from those crates can still set `RUST_LOG` explicitly.
///
/// `default_level` is the global default; `component` is the binary/library
/// name (kept at the same level so its own DEBUG events still surface).
pub fn default_env_filter_directive(default_level: Level, component: &str) -> String {
    // Crates we explicitly pin to INFO. Order matters only for readability.
    const NOISY_AT_DEBUG: &[&str] = &[
        // Originally suppressed (pre-2026-05-30):
        "globset",
        "sqlx",
        // Added 2026-05-30 after the platform security campaign Bug E:
        // `ah session list` in a debug build was prefixing real output with
        // multiple lines of hyper/reqwest/h2 DEBUG noise per request.
        "hyper",
        "hyper_util",
        "reqwest",
        "h2",
        "tower",
        "rustls",
    ];
    let level = level_filter_directive(default_level);
    let component = component.replace('-', "_");
    let mut directive = format!("{level},{component}={level}");
    for noisy in NOISY_AT_DEBUG {
        directive.push(',');
        directive.push_str(noisy);
        directive.push_str("=info");
    }
    directive
}

fn level_filter_directive(level: Level) -> &'static str {
    match level {
        Level::ERROR => "error",
        Level::WARN => "warn",
        Level::INFO => "info",
        Level::DEBUG => "debug",
        Level::TRACE => "trace",
    }
}

/// Initialize logging for testing with a buffer
///
/// Returns a writer that can be used to capture log output for assertions.
#[cfg(feature = "tokio")]
pub fn init_for_test(
    component: &str,
    default_level: Level,
) -> std::sync::Arc<std::sync::Mutex<Vec<u8>>> {
    use std::io::Write;
    use std::sync::{Arc, Mutex, MutexGuard};
    use tracing_subscriber::fmt::MakeWriter;

    struct BufferWriter(Arc<Mutex<Vec<u8>>>);
    struct BufferGuard<'a>(MutexGuard<'a, Vec<u8>>);

    impl<'a> Write for BufferGuard<'a> {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for BufferWriter {
        type Writer = BufferGuard<'a>;
        fn make_writer(&'a self) -> Self::Writer {
            BufferGuard(self.0.lock().unwrap())
        }
    }

    let shared = Arc::new(Mutex::new(Vec::new()));
    let writer = BufferWriter(shared.clone());
    init_with_writer(component, default_level, LogFormat::Plaintext, writer)
        .expect("Failed to init test logging");
    shared
}

/// Redact sensitive information from log output
///
/// # Example
/// ```rust
/// use ah_logging::redact;
///
/// let api_key = "sk-1234567890abcdef";
/// tracing::info!(api_key = %redact(api_key), "API key configured");
/// // Output: api_key="[REDACTED]"
/// ```
pub fn redact(_value: impl std::fmt::Display) -> &'static str {
    "[REDACTED]"
}

/// Get a correlation ID for the current operation
///
/// In a real implementation, this might generate a UUID or use
/// request IDs from HTTP headers. For now, returns a simple counter.
pub fn correlation_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!("corr-{}", COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// Extension trait for adding component and operation fields to spans
pub trait TracingExt {
    /// Add component field to the current span
    fn component(self, component: &str) -> Self;

    /// Add operation field to the current span
    fn operation(self, operation: &str) -> Self;
}

impl TracingExt for tracing::Span {
    fn component(self, component: &str) -> Self {
        self.record("component", component);
        self
    }

    fn operation(self, operation: &str) -> Self {
        self.record("operation", operation);
        self
    }
}

/// Test utilities for working with log output
#[cfg(any(test, feature = "test-utils"))]
pub mod test_utils {
    /// Run a binary through its logging path with a planted credential and
    /// check its log (each binary's own redaction test).
    pub mod planted_secret;

    /// Strip ANSI escape sequences from a string
    ///
    /// This is useful for testing log output that may contain ANSI color codes.
    ///
    /// # Example
    /// ```rust
    /// use ah_logging::test_utils::strip_ansi_codes;
    ///
    /// let colored_output = "\x1b[32mHello\x1b[0m World";
    /// let plain_output = strip_ansi_codes(colored_output);
    /// assert_eq!(plain_output, "Hello World");
    /// ```
    #[cfg(feature = "test-utils")]
    pub fn strip_ansi_codes(s: &str) -> String {
        // More comprehensive regex to match ANSI escape sequences
        // This matches \x1b[ followed by any number of digits and semicolons, ending with a letter
        let ansi_regex = regex::Regex::new(r"\x1b\[[0-9;]*[a-zA-Z]").unwrap();
        ansi_regex.replace_all(s, "").to_string()
    }

    /// Strip ANSI escape sequences from a string (fallback implementation)
    ///
    /// This is a simplified version that doesn't require the regex crate.
    /// It handles common ANSI escape sequences but may not catch all edge cases.
    #[cfg(not(feature = "test-utils"))]
    pub fn strip_ansi_codes(s: &str) -> String {
        // Simple implementation for basic ANSI escape sequence removal
        // This handles \x1b[ followed by non-letter characters, then a letter
        let mut result = String::with_capacity(s.len());
        let mut chars = s.chars().peekable();

        while let Some(ch) = chars.next() {
            if ch == '\x1b' && chars.peek() == Some(&'[') {
                // Skip the escape sequence
                chars.next(); // consume '['
                // Skip until we find a letter (the end of the escape sequence)
                for ch in chars.by_ref() {
                    if ch.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                result.push(ch);
            }
        }

        result
    }
}

/// The format and limits the process's file log was set up with, for
/// [`write_record_now`], which writes to it without the logging pipeline.
static CURRENT_LOG_FILE_SETUP: OnceLock<(LogFormat, file_logging::FileLoggingConfig)> =
    OnceLock::new();

/// The name of the thread that writes the file log ([`init_to_file_with_config`]).
const LOG_WRITER_THREAD: &str = "ah-log-writer";

/// Record a panic in the process's log file, synchronously, from a panic hook
/// (specs/Logging-Guidelines.md § Panics).
///
/// Release builds abort on a panic, which discards the records still queued
/// for the background log writer, and the standard library prints the panic
/// only to stderr: for a viewer that is the terminal it panicked over, often
/// one that is gone (a closed tmux pane, where every write fails). So the
/// hook writes this one record itself, through the same secure writer the
/// log uses (its directory, permission and rotation rules), scrubbed of
/// secrets as every record is.
///
/// The record names the message, where the panic happened, the thread and
/// the process. It is written only when the process logs to a file; a
/// process that logs to stderr has the standard library's message there. A
/// panic on the log-writer thread itself is not recorded: that thread may
/// hold the log's lock. The hook waits at most [`SYNC_RECORD_DEADLINE`] for
/// the record, so a log locked by a stopped process does not keep this one
/// from aborting. Before that, the records still queued for the background
/// writer are written ([`flush_log_queue`], bounded the same way), so the
/// panic record follows the records logged before the panic, as the kept
/// notices of a stop do, and an abort does not discard them. Every failure is
/// ignored: a panic hook has nowhere to report one. A build that unwinds
/// (development, tests) records every panic too, caught ones included.
pub fn record_panic(info: &std::panic::PanicHookInfo<'_>) {
    let thread = std::thread::current();
    let thread_name = thread.name().unwrap_or("unnamed");
    // The log writer may hold the log's lock; a panic on the helper below
    // would only start another.
    if thread_name == LOG_WRITER_THREAD || thread_name == SYNC_RECORD_THREAD {
        return;
    }
    let Some(path) = CURRENT_LOG_FILE_PATH.get() else {
        return;
    };
    flush_log_queue();
    let payload = info.payload();
    let message = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or("(a panic payload that is not a string)");
    let location = info
        .location()
        .map(|location| {
            format!(
                "{}:{}:{}",
                location.file(),
                location.line(),
                location.column()
            )
        })
        .unwrap_or_else(|| "unknown".to_string());
    let timestamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    let (message, location, thread_name) = (message.to_string(), location, thread_name.to_string());
    let pid = std::process::id();
    write_record_now(path.clone(), move |format| {
        panic_record(format, &timestamp, &message, &location, &thread_name, pid)
    });
}

/// Write the records `records` builds, in the log's format, to the log file
/// at `path` before returning, waiting at most [`SYNC_RECORD_DEADLINE`]; for
/// a process that may end right after ([`record_panic`],
/// [`write_kept_notices_to_log_file`]). Every failure is ignored.
///
/// Written by a helper thread waited for a bounded time: the log is shared
/// with other processes, and one stopped while it holds the log's lock must
/// not keep this one from ending. `records` runs there too, so a scrubber
/// that cannot finish on this thread (its patterns being built when a panic
/// struck) holds up only the helper.
fn write_record_now(path: PathBuf, records: impl FnOnce(LogFormat) -> String + Send + 'static) {
    let (format, config) = CURRENT_LOG_FILE_SETUP.get().cloned().unwrap_or((
        LogFormat::Plaintext,
        file_logging::FileLoggingConfig::default(),
    ));
    let (done, finished) = std::sync::mpsc::channel();
    let helper =
        std::thread::Builder::new().name(SYNC_RECORD_THREAD.to_string()).spawn(move || {
            let records = records(format);
            if let Ok(mut writer) = file_logging::SecureFileWriter::new(&path, config, format) {
                let _ = std::io::Write::write_all(&mut writer, records.as_bytes());
            }
            let _ = done.send(());
        });
    if helper.is_ok() {
        let _ = finished.recv_timeout(SYNC_RECORD_DEADLINE);
    }
}

/// How long [`write_record_now`] waits for its records to be written.
const SYNC_RECORD_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);

/// The thread [`write_record_now`] writes from.
const SYNC_RECORD_THREAD: &str = "ah-log-sync-record";

/// The queue of the process's file log's background writer
/// ([`init_to_file_with_filter`]), for [`flush_log_queue`].
static LOG_QUEUE: OnceLock<tracing_appender::non_blocking::NonBlocking> = OnceLock::new();

/// Whether the background writer was told to stop (its [`LoggingGuard`]
/// dropped).
static LOG_WRITER_STOPPED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// The flushes [`flush_log_queue`] asked for and the latest one the
/// background writer reached, by ticket.
struct FlushTickets {
    issued: u64,
    reached: u64,
}

static FLUSH_TICKETS: std::sync::Mutex<FlushTickets> = std::sync::Mutex::new(FlushTickets {
    issued: 0,
    reached: 0,
});

/// Notified each time the background writer reaches a flush ticket.
static FLUSH_REACHED: std::sync::Condvar = std::sync::Condvar::new();

fn flush_tickets() -> std::sync::MutexGuard<'static, FlushTickets> {
    FLUSH_TICKETS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What a flush puts in the background writer's queue, followed by its
/// ticket (8 bytes, little-endian). No record is this: every formatted record
/// ends with a newline.
const FLUSH_MARKER: &[u8] = b"\0ah-logging: flush the log queue\0";

/// The background writer's writer: a flush marker ([`flush_log_queue`]) is
/// not written but reported as reached, once every record queued before it
/// is written; everything else goes to `inner`.
struct FlushMarkingWriter<W> {
    inner: W,
}

impl<W: std::io::Write> std::io::Write for FlushMarkingWriter<W> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let Some(ticket) = flush_marker_ticket(buffer) else {
            return self.inner.write(buffer);
        };
        let _ = self.inner.flush();
        let mut tickets = flush_tickets();
        tickets.reached = tickets.reached.max(ticket);
        FLUSH_REACHED.notify_all();
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// The ticket of the flush marker `buffer` is, if it is one.
fn flush_marker_ticket(buffer: &[u8]) -> Option<u64> {
    let ticket = buffer.strip_prefix(FLUSH_MARKER)?;
    Some(u64::from_le_bytes(ticket.try_into().ok()?))
}

/// Wait until the background log writer has written every record queued
/// before this call, at most [`SYNC_RECORD_DEADLINE`]; for a writer of
/// records outside that queue ([`write_kept_notices_to_log_file`],
/// [`record_panic`]) whose records must come after them. Does nothing
/// without a file log, once its writer was told to stop, or on that writer's
/// own thread.
///
/// A marker with a ticket goes through the queue, behind those records;
/// the writer reports each marker it reaches, and the queue keeps its order,
/// so reaching this call's ticket, or a later one, means they are written.
/// The queue drops what does not fit (`lossy`): a marker dropped so is
/// counted with the dropped records, and the wait then ends at the deadline.
/// The wait is bounded because the log is shared with other processes, one
/// of which may hold its lock. It blocks, so never from a signal handler.
fn flush_log_queue() {
    if std::thread::current().name() == Some(LOG_WRITER_THREAD) {
        return;
    }
    let Some(queue) = LOG_QUEUE.get() else {
        return;
    };
    if LOG_WRITER_STOPPED.load(std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let ticket = {
        let mut tickets = flush_tickets();
        tickets.issued += 1;
        tickets.issued
    };
    let mut marker = FLUSH_MARKER.to_vec();
    marker.extend_from_slice(&ticket.to_le_bytes());
    let _ = std::io::Write::write_all(&mut queue.clone(), &marker);
    let deadline = std::time::Instant::now() + SYNC_RECORD_DEADLINE;
    let mut tickets = flush_tickets();
    while tickets.reached < ticket {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return;
        }
        tickets = FLUSH_REACHED
            .wait_timeout(tickets, left)
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .0;
    }
}

/// One of ah-logging's own notices as a WARN record of target `ah_logging`,
/// in the log's own format, scrubbed of secrets like every record.
fn notice_record(format: LogFormat, timestamp: &str, notice: &str) -> String {
    let notice = ah_rest_api_contract::redaction::redact_secret_tokens(notice);
    match format {
        LogFormat::Plaintext => {
            let notice = notice.escape_debug();
            format!("{timestamp}  WARN ah_logging: {notice}\n")
        }
        LogFormat::Json => {
            let mut line = serde_json::json!({
                "timestamp": timestamp,
                "level": "WARN",
                "target": "ah_logging",
                "fields": { "message": notice },
            })
            .to_string();
            line.push('\n');
            line
        }
    }
}

/// One panic record in the log's own format: a line like the plaintext
/// formatter's, or one JSON object like the JSON formatter's. The message and
/// location are scrubbed of secrets before they are escaped: an escape (`\n`
/// before a key) would hide a secret from the scrubber's word boundary.
fn panic_record(
    format: LogFormat,
    timestamp: &str,
    message: &str,
    location: &str,
    thread: &str,
    pid: u32,
) -> String {
    let message = ah_rest_api_contract::redaction::redact_secret_tokens(message);
    let location = ah_rest_api_contract::redaction::redact_secret_tokens(location);
    match format {
        LogFormat::Plaintext => {
            // One line: a message with newlines is escaped as `\n`.
            let message = message.escape_debug();
            format!(
                "{timestamp} ERROR panic: panicked: {message} \
                 location={location} thread={thread} pid={pid}\n"
            )
        }
        LogFormat::Json => {
            let mut line = serde_json::json!({
                "timestamp": timestamp,
                "level": "ERROR",
                "target": "panic",
                "fields": {
                    "message": format!("panicked: {message}"),
                    "location": location,
                    "thread": thread,
                    "pid": pid,
                },
            })
            .to_string();
            line.push('\n');
            line
        }
    }
}

#[cfg(test)]
mod tests {
    use ah_process_output::ReliableOutput;
    /// Set in the child of
    /// `a_panic_that_ends_the_process_is_reported_although_stderr_is_reserved`:
    /// the log file it writes.
    const ABORTING_CHILD_LOG: &str = "AH_TEST_ABORTING_PANIC_LOG";

    /// When a panic ends the process (`panic = "abort"`, the release profile),
    /// the reservation never ends: the notices kept so far and the panic's are
    /// written by the hook, in order, before the process goes. The test binary
    /// unwinds, so the child installs the hook of a process that a panic ends
    /// and then exits without ending its reservation, as the abort would.
    #[test]
    fn a_panic_that_ends_the_process_is_reported_although_stderr_is_reserved() {
        if let Some(log) = std::env::var_os(ABORTING_CHILD_LOG) {
            let log = std::path::PathBuf::from(log);
            let _guard = super::init_to_file_with_config(
                "aborting-panic-test",
                super::Level::INFO,
                super::LogFormat::Plaintext,
                &log,
                super::FileLoggingConfig::default(),
            )
            .expect("file logging");
            super::install_panic_hook_ending_the_process(true);
            let _reservation = super::reserve_stderr();
            super::report_stderr(format_args!("ah-logging: a notice kept before the panic"));
            let _ = std::thread::Builder::new()
                .name("while-the-agent-runs".to_string())
                .spawn(|| panic!("injected panic that ends the process"))
                .expect("spawn")
                .join();
            std::process::exit(134);
        }
        let dir = tempfile::tempdir().expect("temp dir");
        let log = dir.path().join("aborting.log");
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "tests::a_panic_that_ends_the_process_is_reported_although_stderr_is_reserved",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(ABORTING_CHILD_LOG, &log)
            .env_remove("RUST_LOG")
            .reliable_output()
            .expect("the child runs");
        assert_eq!(output.status.code(), Some(134), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let kept = stderr.find("a notice kept before the panic");
        let panicked = stderr.find("'while-the-agent-runs' panicked");
        assert!(
            kept.is_some() && panicked.is_some() && kept < panicked,
            "the kept notice, then the panic's, are on stderr:\n{stderr}"
        );
        assert!(
            stderr.contains(&log.display().to_string()),
            "the notice names the log file:\n{stderr}"
        );
    }

    /// A panic record is one line (plaintext) or one JSON object, names the
    /// message, location, thread and process, and carries no secret, even one
    /// right after a newline the record escapes.
    #[test]
    fn a_panic_record_is_one_scrubbed_record_in_the_logs_format() {
        let key = "sk-ant-api03-0123456789abcdefghijklmnopqrstuvwxyzABCDEF";
        let message = format!("bad config:\n{key}\tand ahpx_0123456789abcdefABCDEF");
        let plain = super::panic_record(
            super::LogFormat::Plaintext,
            "2026-11-07T13:23:03.000000Z",
            &message,
            "crates/ah-cli/src/run_sessions.rs:1160:9",
            "settle",
            42,
        );
        assert_eq!(plain.matches('\n').count(), 1, "one line: {plain}");
        assert!(
            plain.starts_with("2026-11-07T13:23:03.000000Z ERROR panic: panicked: bad config:\\n"),
            "{plain}"
        );
        assert!(
            plain
                .contains("location=crates/ah-cli/src/run_sessions.rs:1160:9 thread=settle pid=42"),
            "{plain}"
        );
        let json = super::panic_record(
            super::LogFormat::Json,
            "2026-11-07T13:23:03.000000Z",
            &message,
            "x.rs:1:2",
            "settle",
            42,
        );
        let value: serde_json::Value =
            serde_json::from_str(json.trim_end()).expect("one JSON object");
        assert_eq!(value["level"], "ERROR");
        assert_eq!(value["fields"]["location"], "x.rs:1:2");
        assert_eq!(value["fields"]["pid"], 42);
        for record in [&plain, &json] {
            assert!(
                !record.contains("sk-ant-api03"),
                "the key is scrubbed: {record}"
            );
            assert!(
                !record.contains("ahpx_0123"),
                "the token is scrubbed: {record}"
            );
        }
    }

    use super::*;
    use std::sync::{Mutex, OnceLock};
    use tracing::{debug, error, info, trace, warn};

    fn env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    /// Defect A of `issues/2026-11-05-leaked-test-daemons-poll-host-zfs-and-melt-the-host.org`:
    /// a dev-mode daemon of a worktree kept its state in the worktree's
    /// namespace but wrote the user's own daemon's `daemon.log`. In dev mode
    /// the default daemon log is in the same `{dirname}-{hash}` namespace as
    /// the state; the user's own log is never the answer.
    #[test]
    fn a_dev_mode_daemon_log_is_namespaced_like_its_state() {
        let _guard = env_lock().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = tempfile::tempdir().expect("tempdir");
        let saved: Vec<(&str, Option<std::ffi::OsString>)> = [
            "AH_DEV_MODE",
            "HOME",
            "XDG_DATA_HOME",
            AH_LOG_FILE_ENV,
            "AH_INSTANCE_NAME",
        ]
        .into_iter()
        .map(|key| (key, std::env::var_os(key)))
        .collect();
        std::env::set_var("AH_DEV_MODE", "1");
        std::env::set_var("HOME", root.path());
        std::env::set_var("XDG_DATA_HOME", root.path().join("data"));
        std::env::remove_var(AH_LOG_FILE_ENV);
        std::env::remove_var("AH_INSTANCE_NAME");

        // The test runs in this crate's directory, inside the checkout.
        let suffix = ah_domain_types::get_worktree_suffix();
        let daemon_log = get_standard_log_path_for_component("daemon");

        for (key, value) in saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        let suffix = suffix.expect("a dev build in dev mode inside a worktree has a namespace");
        let primary = if cfg!(target_os = "macos") {
            root.path().join("Library/Logs")
        } else {
            root.path().join("data/agent-harbor")
        };
        assert_ne!(
            daemon_log,
            primary.join("daemon.log"),
            "a dev-mode daemon must not log to the user's own daemon.log"
        );
        let namespace = if cfg!(target_os = "macos") {
            primary.join("agent-harbor").join(&suffix)
        } else {
            primary.join(&suffix)
        };
        assert_eq!(daemon_log, namespace.join("daemon.log"));
    }

    /// Production (no namespace) logs to the primary location; a namespace
    /// goes below Agent Harbor's own log directory.
    #[test]
    fn the_log_dir_is_the_primary_without_a_namespace_and_below_it_with_one() {
        let primary = std::path::Path::new("/u/logs");
        assert_eq!(log_dir_for(primary, None), primary);
        assert_eq!(log_dir_for(primary, Some("")), primary);
        let expected = if cfg!(target_os = "macos") {
            primary.join("agent-harbor/wt-0123abcd")
        } else {
            primary.join("wt-0123abcd")
        };
        assert_eq!(log_dir_for(primary, Some("wt-0123abcd")), expected);
    }

    /// The primary log directory is read from the user's environment.
    #[test]
    fn the_primary_log_dir_follows_the_platform_resolution() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |key: &str| {
                pairs
                    .iter()
                    .find(|(name, _)| *name == key)
                    .map(|(_, value)| std::ffi::OsString::from(value))
            }
        };
        let home_only = primary_log_dir_with(env(&[("HOME", "/u")]));
        let with_data = primary_log_dir_with(env(&[("HOME", "/u"), ("XDG_DATA_HOME", "/x")]));
        let relative_data = primary_log_dir_with(env(&[("HOME", "/u"), ("XDG_DATA_HOME", "x")]));
        if cfg!(target_os = "linux") {
            assert_eq!(
                home_only,
                Some(PathBuf::from("/u/.local/share/agent-harbor"))
            );
            assert_eq!(with_data, Some(PathBuf::from("/x/agent-harbor")));
            assert_eq!(
                relative_data, home_only,
                "a relative XDG_DATA_HOME is ignored"
            );
        }
        if cfg!(target_os = "macos") {
            assert_eq!(home_only, Some(PathBuf::from("/u/Library/Logs")));
            assert_eq!(with_data, home_only);
        }
        if cfg!(any(target_os = "linux", target_os = "macos")) {
            assert_eq!(primary_log_dir_with(env(&[])), None);
        }
    }

    /// Since 0a7f8433136 a daemon isolated by `AH_HOME` logs inside it, not in the user's own
    /// log directory; `AH_LOG_FILE` still wins, and without `AH_HOME` the
    /// standard location is used.
    #[test]
    fn an_isolated_daemon_logs_inside_its_ah_home() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |key: &str| {
                pairs
                    .iter()
                    .find(|(name, _)| *name == key)
                    .map(|(_, value)| std::ffi::OsString::from(value))
            }
        };
        let standard = || PathBuf::from("/u/.local/share/agent-harbor/daemon.log");
        // `/t/ah-home` is absolute on Unix; on Windows it gains the current
        // drive, as any rooted path the spawner hands over would.
        let ah_home = std::path::absolute("/t/ah-home").expect("absolute");
        assert_eq!(
            daemon_log_path_with(env(&[("AH_HOME", "/t/ah-home")]), standard),
            ah_home.join("daemon.log")
        );
        assert_eq!(
            daemon_log_path_with(
                env(&[("AH_HOME", "/t/ah-home"), ("AH_INSTANCE_NAME", "dev")]),
                standard
            ),
            ah_home.join("daemon-dev.log")
        );
        assert_eq!(
            daemon_log_path_with(
                env(&[("AH_HOME", "/t/ah-home"), (AH_LOG_FILE_ENV, "/x/ah.log")]),
                || PathBuf::from("/x/ah.log")
            ),
            PathBuf::from("/x/ah.log"),
            "AH_LOG_FILE names the log of every component, the daemon's included"
        );
        assert_eq!(daemon_log_path_with(env(&[]), standard), standard());
        assert_eq!(
            daemon_log_path_with(env(&[("AH_HOME", "")]), standard),
            standard(),
            "an empty AH_HOME is no state root"
        );
        let relative = daemon_log_path_with(env(&[("AH_HOME", "rel/home")]), standard);
        assert!(relative.is_absolute(), "{}", relative.display());
        assert!(
            relative.ends_with("rel/home/daemon.log"),
            "{}",
            relative.display()
        );
    }

    /// An explicit `--log-file` is the log, whatever the mode.
    #[test]
    fn an_explicit_log_file_is_honoured() {
        let args = CliLoggingArgs {
            log_level: None,
            log_format: None,
            log_dir: None,
            log_file: Some("/explicit/daemon.log".to_string()),
        };
        assert_eq!(
            args.resolve_log_path("agent-harbor"),
            PathBuf::from("/explicit/daemon.log")
        );
    }

    /// Verifies that redact() masks sensitive data in Display and Debug.
    #[test]
    fn test_redact() {
        let redacted = redact("sensitive-data");
        assert_eq!(format!("{}", redacted), "[REDACTED]");
        // Debug formatting adds quotes, so we expect "\"[REDACTED]\""
        assert_eq!(format!("{:?}", redacted), "\"[REDACTED]\"");
    }

    /// Verifies that correlation_id() generates unique IDs with corr- prefix.
    #[test]
    fn test_correlation_id() {
        let id1 = correlation_id();
        let id2 = correlation_id();
        assert_ne!(id1, id2);
        assert!(id1.starts_with("corr-"));
        assert!(id2.starts_with("corr-"));
    }

    /// Verifies that trace! calls compile differently in debug vs release builds.
    #[test]
    fn test_trace_compile_out() {
        // This test verifies that trace! calls are compiled out in release builds
        // In debug builds, this should execute
        // In release builds, this should be compiled out
        #[cfg(debug_assertions)]
        {
            // In debug builds, trace should be available
            trace!("This is a trace message in debug build");
        }

        #[cfg(not(debug_assertions))]
        {
            // In release builds, trace calls should be compiled out
            // We can't test this directly, but the fact that this compiles
            // means trace! is defined as a no-op in release builds
        }
    }

    /// Verifies that all log level macros (error, warn, info, debug) are available.
    #[test]
    fn test_log_levels() {
        // Test that all log levels are available
        error!("Test error message");
        warn!("Test warning message");
        info!("Test info message");
        debug!("Test debug message");

        #[cfg(debug_assertions)]
        trace!("Test trace message");
    }

    /// Verifies that TracingExt component and operation methods work on spans.
    #[test]
    fn test_tracing_ext() {
        // Test that TracingExt methods work
        let span = tracing::info_span!("test_span");
        let span = span.component("test-component");
        let span = span.operation("test-operation");

        // The span should be properly configured
        let _enter = span.enter();
    }

    /// Verifies that init_for_test initializes tracing for test environments.
    #[cfg(feature = "tokio")]
    #[tokio::test]
    async fn test_init_for_test() {
        let _buffer = init_for_test("test-component", Level::INFO);
        info!("Test message");
        // In a real test, we'd check the buffer contents
    }

    /// Verifies that Level enum values are properly defined.
    #[test]
    fn test_level_conversion() {
        // Test that string to Level conversion works as expected
        // This is tested indirectly through the CLI usage
        let level = Level::INFO;
        assert_eq!(level, Level::INFO);
    }

    /// Verifies that CliLogLevel converts correctly to tracing::Level.
    #[test]
    fn test_cli_log_level_conversion() {
        // Test CliLogLevel to Level conversion
        assert_eq!(Level::from(CliLogLevel::Error), Level::ERROR);
        assert_eq!(Level::from(CliLogLevel::Warn), Level::WARN);
        assert_eq!(Level::from(CliLogLevel::Info), Level::INFO);
        assert_eq!(Level::from(CliLogLevel::Debug), Level::DEBUG);
        assert_eq!(Level::from(CliLogLevel::Trace), Level::TRACE);
    }

    /// Verifies that CliLogLevel Display produces lowercase level names.
    #[test]
    fn test_cli_log_level_display() {
        // Test CliLogLevel Display implementation
        assert_eq!(format!("{}", CliLogLevel::Error), "error");
        assert_eq!(format!("{}", CliLogLevel::Warn), "warn");
        assert_eq!(format!("{}", CliLogLevel::Info), "info");
        assert_eq!(format!("{}", CliLogLevel::Debug), "debug");
        assert_eq!(format!("{}", CliLogLevel::Trace), "trace");
    }

    /// Bug E: in a debug build, the default EnvFilter directive used to be
    /// `DEBUG,agent-harbor=DEBUG,globset=info,sqlx=info`, which let hyper /
    /// hyper_util / reqwest / h2 spam stderr with TCP-connect and pool-pool
    /// noise on every `ah session list` invocation. They must be pinned to
    /// INFO by default; users who want them at DEBUG can still set RUST_LOG.
    #[test]
    fn default_env_filter_suppresses_http_transport_crates_in_debug_builds() {
        let directive = default_env_filter_directive(Level::DEBUG, "agent-harbor");
        // Global default + component are at DEBUG so `ah_*` instrumentation
        // still surfaces. EnvFilter targets use Rust module/crate spelling,
        // so hyphenated binary names are normalized to underscores.
        assert!(
            directive.starts_with("debug,agent_harbor=debug,"),
            "global + component must stay at DEBUG; got `{directive}`"
        );
        // Every well-known noisy crate is forced down to INFO.
        for noisy in ["hyper", "hyper_util", "reqwest", "h2", "tower", "rustls"] {
            let needle = format!("{noisy}=info");
            assert!(
                directive.contains(&needle),
                "default filter must suppress {noisy} at DEBUG (looking for `{needle}` in `{directive}`)"
            );
        }
        // Pre-existing suppressions still in place.
        assert!(directive.contains("globset=info"), "{directive}");
        assert!(directive.contains("sqlx=info"), "{directive}");
        // The directive parses cleanly with EnvFilter (catches typos).
        EnvFilter::new(&directive);
    }

    /// Verifies that CliLogLevel defaults to Info.
    #[test]
    fn test_cli_log_level_default() {
        // Test that CliLogLevel defaults to Info
        let default: CliLogLevel = Default::default();
        assert_eq!(default, CliLogLevel::Info);
    }

    /// Verifies that CliLoggingArgs has correct file logging defaults.
    #[test]
    fn test_cli_logging_args_defaults() {
        let _guard = env_lock().lock().expect("env lock poisoned");
        let prev_log_file = std::env::var_os(AH_LOG_FILE_ENV);
        std::env::remove_var(AH_LOG_FILE_ENV);

        // Test that CliLoggingArgs has sensible defaults
        let args = CliLoggingArgs::default();

        // Non-TUI binary with no file options should log to console
        assert!(!args.should_log_to_file(false)); // Should be false for non-TUI with no file options

        // TUI binary should always log to file
        assert!(args.should_log_to_file(true)); // Should be true for TUI

        // Non-TUI with log_file should log to file
        let args_with_file = CliLoggingArgs {
            log_file: Some("test.log".to_string()),
            ..Default::default()
        };
        assert!(args_with_file.should_log_to_file(false)); // Should be true when log_file is provided

        // AH_LOG_FILE is the exec-boundary path override used by agent and
        // daemon subprocesses, so it must also opt non-TUI commands into file
        // logging when no CLI file flags are present.
        std::env::set_var(AH_LOG_FILE_ENV, "env-provided.log");
        assert!(CliLoggingArgs::default().should_log_to_file(false));

        match prev_log_file {
            Some(value) => std::env::set_var(AH_LOG_FILE_ENV, value),
            None => std::env::remove_var(AH_LOG_FILE_ENV),
        }
    }

    /// Verifies that component log paths use platform-specific directories.
    #[test]
    fn test_standard_log_path_for_component() {
        // Isolate this test from dashboard/session env vars set in parent shells.
        let prev_instance = std::env::var("AH_INSTANCE_NAME").ok();
        let prev_log_file = std::env::var(AH_LOG_FILE_ENV).ok();
        std::env::remove_var("AH_INSTANCE_NAME");
        std::env::remove_var(AH_LOG_FILE_ENV);

        // Test that component-specific log paths are generated correctly
        let path = get_standard_log_path_for_component("test-component");
        let path_str = path.to_string_lossy();

        // Should end with test-component.log
        assert!(path_str.ends_with("test-component.log"));

        // Should be in the standard log directory
        #[cfg(target_os = "macos")]
        assert!(path_str.contains("Library/Logs"), "{path_str}");

        // On Linux the standard directory is the XDG data dir, which is
        // `$HOME/.local/share` only when `XDG_DATA_HOME` is unset. The suite
        // runner sets it for the whole run -- `0da9ac5ea4` keeps tests off the
        // real one -- so asserting the literal `.local/share` was asserting
        // the absence of that redirect rather than anything about the path:
        // it read `/var/tmp/.aht-<hash>/run-<pid>/xdg-data/...` and failed.
        // Check what the function is actually for, which is that the path
        // lands under the data directory in effect.
        #[cfg(target_os = "linux")]
        match std::env::var_os("XDG_DATA_HOME") {
            Some(data_home) => {
                let data_home = std::path::Path::new(&data_home);
                assert!(
                    path.starts_with(data_home),
                    "{path_str} is not under XDG_DATA_HOME {}",
                    data_home.display()
                );
            }
            None => assert!(path_str.contains(".local/share"), "{path_str}"),
        }

        #[cfg(target_os = "windows")]
        assert!(path_str.contains("AppData"), "{path_str}");

        match prev_instance {
            Some(val) => std::env::set_var("AH_INSTANCE_NAME", val),
            None => std::env::remove_var("AH_INSTANCE_NAME"),
        }
        match prev_log_file {
            Some(val) => std::env::set_var(AH_LOG_FILE_ENV, val),
            None => std::env::remove_var(AH_LOG_FILE_ENV),
        }
    }

    /// Verifies that AH_INSTANCE_NAME appends the instance name to log filenames.
    ///
    /// This test uses a serialized env-var guard to avoid races with other tests
    /// that read/write AH_INSTANCE_NAME or AH_LOG_FILE.
    #[test]
    fn test_log_path_includes_instance_name() {
        // Snapshot existing env vars so we can restore them after the test.
        let prev_instance = std::env::var("AH_INSTANCE_NAME").ok();
        let prev_log_file = std::env::var(AH_LOG_FILE_ENV).ok();

        // Remove AH_LOG_FILE so it doesn't short-circuit the path logic.
        std::env::remove_var(AH_LOG_FILE_ENV);

        // Set AH_INSTANCE_NAME and verify the derived filename.
        std::env::set_var("AH_INSTANCE_NAME", "dev");
        let path = get_standard_log_path_for_component("ah-tui");
        let filename = path.file_name().expect("log path should have a filename").to_string_lossy();
        assert_eq!(
            filename, "ah-tui-dev.log",
            "expected instance-qualified log filename"
        );

        // Verify the parent directory is unchanged from the default.
        let default_path = get_standard_log_path();
        assert_eq!(
            path.parent(),
            default_path.parent(),
            "instance-qualified path should share the same parent directory"
        );

        // Restore env vars.
        match prev_instance {
            Some(val) => std::env::set_var("AH_INSTANCE_NAME", val),
            None => std::env::remove_var("AH_INSTANCE_NAME"),
        }
        match prev_log_file {
            Some(val) => std::env::set_var(AH_LOG_FILE_ENV, val),
            None => std::env::remove_var(AH_LOG_FILE_ENV),
        }
    }

    /// Verifies that an empty AH_INSTANCE_NAME is treated as absent (no suffix).
    #[test]
    fn test_log_path_ignores_empty_instance_name() {
        let prev_instance = std::env::var("AH_INSTANCE_NAME").ok();
        let prev_log_file = std::env::var(AH_LOG_FILE_ENV).ok();

        std::env::remove_var(AH_LOG_FILE_ENV);
        std::env::set_var("AH_INSTANCE_NAME", "");

        let path = get_standard_log_path_for_component("ah-tui");
        let filename = path.file_name().expect("log path should have a filename").to_string_lossy();
        assert_eq!(
            filename, "ah-tui.log",
            "empty instance name should not produce a suffix"
        );

        // Restore env vars.
        match prev_instance {
            Some(val) => std::env::set_var("AH_INSTANCE_NAME", val),
            None => std::env::remove_var("AH_INSTANCE_NAME"),
        }
        match prev_log_file {
            Some(val) => std::env::set_var(AH_LOG_FILE_ENV, val),
            None => std::env::remove_var(AH_LOG_FILE_ENV),
        }
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    /// A hand-parsed binary gets the logging flags in both spellings, from
    /// anywhere on its command line, and the rest of it unchanged.
    #[test]
    fn split_from_takes_the_logging_flags_out_of_a_hand_parsed_command_line() {
        let (logging, rest) = CliLoggingArgs::split_from([
            "worker",
            "--origin",
            "https://example.com",
            "--log-level",
            "debug",
            "--headful",
            "--log-file=/tmp/worker.log",
            "--log-format=json",
            "--log-dir",
            "/tmp/logs",
            "--task-id",
            "t1",
        ])
        .expect("valid logging flags");
        assert_eq!(logging.log_level, Some(CliLogLevel::Debug));
        assert_eq!(logging.log_format, Some(LogFormat::Json));
        assert_eq!(logging.log_file.as_deref(), Some("/tmp/worker.log"));
        assert_eq!(logging.log_dir.as_deref(), Some("/tmp/logs"));
        assert_eq!(
            rest,
            strings(&[
                "worker",
                "--origin",
                "https://example.com",
                "--headful",
                "--task-id",
                "t1"
            ])
        );
    }

    /// Arguments after `--` belong to whatever the binary passes them to, so
    /// a `--log-level` there is left alone.
    #[test]
    fn split_from_leaves_logging_flags_after_the_terminator_alone() {
        let (logging, rest) = CliLoggingArgs::split_from([
            "tool",
            "--log-level=warn",
            "run",
            "--",
            "--log-level",
            "trace",
        ])
        .expect("valid logging flags");
        assert_eq!(logging.log_level, Some(CliLogLevel::Warn));
        assert_eq!(
            rest,
            strings(&["tool", "run", "--", "--log-level", "trace"])
        );
    }

    /// Without logging flags nothing is taken, and the binary keeps the
    /// default level it passes to `init_with_default_level`.
    #[test]
    fn split_from_without_logging_flags_changes_nothing() {
        let (logging, rest) =
            CliLoggingArgs::split_from(["tool", "--other", "value"]).expect("no logging flags");
        assert!(logging.is_empty());
        assert_eq!(rest, strings(&["tool", "--other", "value"]));
    }

    /// A bad value or a missing one is clap's error, as it is for a binary
    /// that flattens the struct.
    #[test]
    fn split_from_rejects_bad_logging_flags() {
        for args in [
            strings(&["tool", "--log-level", "loud"]),
            strings(&["tool", "--log-format=xml"]),
            strings(&["tool", "--log-file"]),
            strings(&["tool", "--log-level", "debug", "--log-level", "info"]),
        ] {
            assert!(
                CliLoggingArgs::split_from(args.clone()).is_err(),
                "{args:?} should be rejected"
            );
        }
    }
}
