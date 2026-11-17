# Logging Guidelines

<!-- cspell:ignore MACSB -->

## Overview

This document establishes the logging standards for the Agent Harbor codebase. Consistent logging practices are essential for debugging issues on end-user machines and cloud agent environments. These guidelines ensure that logs provide actionable diagnostic information while maintaining performance and security.

## Log Levels

Use the following log levels with these semantics:

### ERROR

- **Purpose**: Report failures that prevent core functionality from working
- **Examples**:
  - Database connection failures
  - Agent launch failures that cannot be recovered
  - Critical system resource exhaustion
- **When to use**: The application cannot continue with the current operation
- **Impact**: Users should be notified or the operation should fail

### WARN

- **Purpose**: Report recoverable issues or unexpected conditions that may indicate problems
- **Examples**:
  - Agent credential detection failures with fallbacks
  - Deprecated configuration usage
  - Network timeouts with automatic retry
- **When to use**: Something is wrong but the application can continue
- **Impact**: May require user attention or configuration changes

### INFO

- **Purpose**: Report significant application lifecycle events and state changes
- **Examples**:
  - Server startup/shutdown
  - Task launch/completion
  - Major configuration changes
- **When to use**: Normal operation milestones that users or operators care about
- **Impact**: Provides visibility into application behavior

### DEBUG

- **Purpose**: Report detailed internal state for development and troubleshooting
- **Examples**:
  - Function entry/exit with parameters
  - Configuration loading details
  - Connection establishment/teardown
- **When to use**: Information useful for developers debugging issues
- **Impact**: Verbose output that may be too noisy for normal operation

### TRACE

- **Purpose**: Report low-level internal details for deep debugging
- **Examples**:
  - Individual bytes in network protocols
  - Internal state machine transitions
  - Memory allocation details
- **When to use**: Extremely detailed debugging (compile-time disabled in release)
- **Impact**: Very high volume, performance impact in debug builds

## Log Level Selection Criteria

When choosing a log level, consider:

1. **Who is the audience?**
   - ERROR/WARN: End users, operators, support teams
   - INFO: Operators, monitoring systems
   - DEBUG: Developers, support engineers
   - TRACE: Core developers, detailed investigations

2. **What is the frequency?**
   - ERROR: Rare (failures)
   - WARN: Occasional (issues)
   - INFO: Regular but significant events
   - DEBUG: Frequent but bounded
   - TRACE: Very frequent, unbounded

3. **What is the performance impact?**
   - TRACE logs are compiled out in release builds
   - DEBUG logs may impact performance in high-throughput scenarios
   - INFO and above should have minimal performance impact

## Structured Logging

### Field Naming Conventions

Use consistent field names across the codebase:

- `component`: The crate or module name (e.g., `"ah-cli"`, `"ah-core"`)
- `operation`: The operation being performed (e.g., `"launch_agent"`, `"create_task"`)
- `user_id`: User identifier (redact if sensitive)
- `task_id`: Task/session identifier
- `agent_type`: Agent backend (e.g., `"claude"`, `"codex"`)
- `error`: Error message (use Display formatting — but see
  [Error Logging](#error-logging): for an `anyhow::Error` the plain `Display`
  drops every cause, so the ALTERNATE Display is required)
- `error_details`: Additional error context
- `duration_ms`: Operation duration in milliseconds
- `file_path`: File system paths (redact sensitive paths)
- `url`: URLs (redact credentials)

### Correlation IDs

Include correlation IDs for request tracing:

```rust
use tracing::{info, instrument};

#[instrument(fields(operation = "launch_task", task_id = %task.id()))]
async fn launch_task(task: &Task) -> Result<(), Error> {
    info!("Starting task launch");
    // ... implementation ...
    info!("Task launch completed");
}
```

### Sensitive Data Handling

Never log sensitive information:

- API keys, passwords, tokens
- Personal user data
- File contents of configuration files
- Internal system paths that could be used for attacks

Use redaction helpers:

```rust
use ah_logging::redact;

let api_key = "sk-1234567890abcdef";
info!(api_key = %redact(api_key), "API key configured");
// Output: api_key="[REDACTED]"
```

## Panics

Release builds abort on a panic. Two things follow, and both are rules:

- **A panic is recorded in the log file before the process aborts.** The
  standard library prints the panic message only to stderr, and the file log
  is written by a background thread from a queue that an abort discards. The
  panic hook therefore writes one ERROR record itself, through the same writer
  rules as every record (directory, permissions, rotation, secret scrubbing):
  the message, where the panic happened (`file:line:column`), the thread and
  the process id. A panic on the log-writer thread is not recorded, because
  that thread may hold the log's lock, nor one on the helper thread that
  writes the record, and the hook waits at most 2 s for the
  record, so a log locked by a stopped process does not keep the panicking one
  from aborting. Before it writes, the hook waits, also at most 2 s, until the
  background writer has written the records queued before the panic, as the
  kept notices do ([A terminal another program draws on](#a-terminal-another-program-draws-on)):
  the panic record follows what led up to it, and an abort does not discard
  that lead-up. The two waits may hold an abort back by up to about 4 s.
  `ah` installs this hook at startup
  (`ah_logging::record_panic`), and so does the capture wrapper
  `llm-api-proxy` when it logs to a file (`ah_logging::install_panic_hook`).
  The session-file audit worker replaces it on purpose, because its panic
  messages may quote session records. Other binaries that log to a file (the
  snapshots daemon, the test agents) do not install it yet.
- **A failed write to stdout or stderr is not a panic.** A viewer's stderr is
  the terminal it runs in, which may be gone (a closed tmux pane, where every
  write fails with `EIO`), and `println!` and `eprintln!` panic on a failed
  write. Code that writes to the terminal after the work it reports on (a
  run settling, a summary, a complaint) writes through `std::io::Write` and
  ignores the error, after logging what it says. The one exception is the
  broken-pipe convention for stdout, which `ah` keeps: a closed stdout pipe
  ends the process as `SIGPIPE` would.

## A terminal another program draws on

A process whose stdio is a terminal another program draws on writes nothing
there while that program runs. The capture wrapper
(`llm-api-proxy raw-tls-mitm-launch --inherit-child-stdio`) shares the agent's
terminal, on which the agent's TUI is drawn: it logs to a file, and from the
agent's start to its exit it holds `ah_logging::reserve_stderr()`. While a
reservation is held, ah-logging's own stderr notices (an omitted oversized
record, a failed write, dropped records) are kept, at most 64 and then
counted, and written in order when the last reservation ends; the panic hook
of `ah_logging::install_panic_hook` records the panic in the log file and keeps
a one-line notice naming the thread, the location and the log file in place
of the standard library's message. When the panic ends the process (release
builds abort, see [Panics](#panics)), the reservation never ends: the hook
writes the kept notices and its own at once, before the abort
([LLM-Request-Capture.md § The wrapper's own log](LLM-Request-Capture.md#the-wrappers-own-log)).

A process that exits because of a stop (`SIGTERM`, `SIGINT`, `SIGHUP`) it
received while stderr was reserved is leaving a terminal that is being shut
down or interrupted, so the kept notices go to the log file instead: a
reservation ended with `StderrReservation::end_into_log_file` writes them
there, and a process that the signal is about to end, whose reservation never
ends, writes them with `ah_logging::write_kept_notices_to_log_file`. A signal
the process outlives need not be a stop: a Ctrl-C the program on the terminal
handles, after which both carry on, leaves the notices for stderr when the
reservation ends, as without a signal, while the capture wrapper counts a
`SIGTERM` or `SIGHUP` as a stop even when it outlives it. Which exits count
is the caller's to decide
([LLM-Request-Capture.md § The wrapper's own log](LLM-Request-Capture.md#the-wrappers-own-log)).
Each notice becomes one WARN record of target `ah_logging` in the log's own
format, written synchronously through the same writer rules as the panic
record (bounded by the same 2 s wait), and scrubbed of secrets. Before they
are written, the records still queued for the background log writer are
written, so the notices follow every record logged before them; that wait is
bounded by 2 s too, and it is never made from a signal handler (the caller of
`write_kept_notices_to_log_file` is an ordinary thread). The two waits
together may hold a stop back by up to about 4 s before the process ends. The
wait puts a marker into the writer's queue; a queue that is full drops the
marker like a record, and it is counted as one in the dropped records notice
while the wait ends at its deadline. Without a log file they go to stderr.

## Default Log Levels

### Development Environment

- Default level: `debug`
- Enable `trace` with `RUST_LOG=trace` for detailed debugging
- Include source location information

### Release Environment

- Default level: `info`
- Suppress `debug` logs (`trace` logs are eliminated at compile-time)
- Optimize for performance and readability

### Binary-Specific Defaults

- **ah (CLI)**: `info` - Command-line operations should be visible
- **ah-rest-server**: `info` - API operations and errors
- **ah agent start**: `info` - Agent lifecycle events
- **AgentHarborFS daemons**: `warn` - Only log issues, not normal operation
- **Recorder**: `debug` - Recording operations need detailed logging

## Configuration

### Environment Variables

- `RUST_LOG`: Standard tracing filter syntax (recommended for advanced users)
  - `RUST_LOG=info` - Default level
  - `RUST_LOG=ah_core=debug,ah_cli=info` - Component-specific levels
  - `RUST_LOG=trace,ah_agents=off` - Global trace but disable specific components

- `AH_LOG`: Agent Harbor specific log configuration (deprecated, prefer `RUST_LOG`)

## Command-Line Interface Policy

All Agent Harbor binaries MUST follow a consistent logging CLI interface. This ensures users can reliably control logging behavior across the entire software suite.

### Required CLI Parameters

Every Agent Harbor binary MUST support these logging parameters:

#### `--log-level <LEVEL>`

Controls the verbosity of log output.

**Required Values:**

- `error` - Only error conditions
- `warn` - Errors and warnings
- `info` - Errors, warnings, and informational messages (default for release builds)
- `debug` - All above plus debug information
- `trace` - All above plus detailed tracing

**Default Values by Binary Type:**

- **CLI tools** (`ah`, `ah-cli`): `info`
- **Servers/daemons** (`ah-rest-server`, `fs-snapshots-daemon`): `info`
- **TUI applications** (`ah-tui`): `info`
- **Agent binaries**: `info`
- **Test/development binaries**: `debug`

**Implementation:**

```rust
#[derive(clap::ValueEnum, Clone, Debug)]
pub enum CliLogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl From<CliLogLevel> for tracing::Level {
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
```

### Automatic Output Destination Selection

Log output destination is determined automatically based on binary type and provided options:

#### **TUI Binaries (Interactive Applications)**

- **Always log to file** - No console output to avoid cluttering the interface
- Use `--log-file` and `--log-dir` to customize the log location
- Default to platform-standard log location if no file options provided

#### **Non-TUI Binaries (Servers, CLI Tools, Daemons)**

- **Log to console by default** - Output goes to stderr in plaintext format
- **Log to file when file options provided** - When `--log-file` or `--log-dir` (or both) are specified, output goes to file in JSON format

**Platform-Specific Log Locations:**

- **macOS**: `~/Library/Logs/agent-harbor/{binary-name}.log`
- **Linux**: `~/.local/share/agent-harbor/{binary-name}.log`
- **Windows**: `%APPDATA%\agent-harbor\{binary-name}.log`

A dev build in dev mode inside a git worktree logs below the worktree's own
`{dirname}-{hash}` directory instead, the component that isolates its state
([Local-State-Channels.md](Local-State-Channels.md)).

Agent Harbor's logs are not sensitive: they must not carry secrets (§ Sensitive Data
Handling), and a sandboxed workload may read
and write them. On macOS `~/Library/Logs` stays read-write inside the sandbox
([Local-Sandboxing-on-macOS.md](Sandboxing/Local-Sandboxing-on-macOS.md)
MACSB-AREQ3, operator decision of 2026-11-17).

#### Daemon log location

The per-user daemon an `ah` command starts on demand (and a hot-upgrade
successor that replaces it) logs to the `--log-file` its spawner passes,
`ah_logging::daemon_log_path`:

1. `AH_LOG_FILE`, when set, as for every component;
2. else, when `AH_HOME` is set, `$AH_HOME/daemon.log`, beside the daemon's
   database, PID file and control socket, which `AH_HOME` already moves
   ([Auto-Daemonization.md § PID file](Auto-Daemonization.md#pid-file)). A
   relative `AH_HOME` is made absolute against the spawner's working
   directory;
3. else `daemon.log` in the platform-standard directory above (in dev mode
   the worktree's namespace).

A daemon isolated by `AH_HOME` thus never writes the user's own `daemon.log`.
Before 2026-11-14 it wrote that file whatever its `AH_HOME`, and under the
test harness it was refused for it
([Auto-Daemonization.md § Test-run binding](Auto-Daemonization.md#test-run-binding);
fixed in 0a7f8433136).
Only the daemon's log follows `AH_HOME`; the logs of `ah` itself and of its
other components stay in the standard directory. That includes a daemon
started directly (`ah server start` with no `--log-file`),
which logs to `acp-access-point.log` there: a test that starts one gives it
`AH_LOG_FILE` or `--log-file` inside its own directory, or the test-harness
guard refuses it outside dev mode.

#### Optional CLI Parameters

These parameters control log output format and file location:

#### `--log-format <FORMAT>`

Controls the output format for log messages.

**Values:**

- `plaintext` - Human-readable format (default)
- `json` - Structured JSON format

#### `--log-file <PATH>`

Specifies a custom log file path.

**Behavior:**

- For TUI binaries: Customizes the log file location (always logs to file)
- For other binaries: Enables file logging and specifies the filename
- Supports absolute and relative paths
- Directory components are resolved relative to `--log-dir` if specified

#### `--log-dir <DIRECTORY>`

Specifies the directory for log files.

**Behavior:**

- For TUI binaries: Customizes the log directory (always logs to file)
- For other binaries: Enables file logging and specifies the directory
- Used as the base directory when `--log-file` contains relative paths
- Defaults to platform-specific log directory when file logging is enabled

#### `AH_LOG_FILE` in a helper `ah` starts

`AH_LOG_FILE` carries `ah`'s log file across `exec` boundaries to the
processes `ah` starts. An agent's shell inside an `ah` session inherits it
too, so a helper binary whose commands are also run by hand applies it only
to the commands `ah` starts, and an explicit `--log-file` / `--log-dir` wins
over it. `llm-api-proxy` takes the flags above on every command (global to
its subcommands) and applies `AH_LOG_FILE` only to
`raw-tls-mitm-launch --inherit-child-stdio`, the one command `ah` starts; a
`proxy` or `serve-remote` run by hand logs to stdout unless a flag names a
file ([LLM-Request-Capture.md § The wrapper's own log](LLM-Request-Capture.md#the-wrappers-own-log)).

### File Security and Retention

File-backed logging is bounded and private by default:

- The active file and each newly generated rotation are limited to 10 MiB.
- Five files are retained in total: the active path, `.1` as the newest
  rotation, through `.4` as the oldest rotation.
- Size is checked continuously while a process is running, not only at startup.
- Regular active and rotated files are created and repaired to mode `0600` on
  Unix. File creation does not inherit a permissive umask.
- The retention passes run when a writer opens the log and whenever it
  rotates, not on every record: rotation repairs every file it keeps to
  `0600` and removes rotations beyond the retained count (which another
  process configured with a larger count may have left). A record that does
  not rotate repairs only the active file it is appended to, and still runs
  the per-write checks below (directory and lock revalidation under the lock,
  the descriptor-relative open of the active file). A rotation loosened or
  planted by another local user is therefore repaired at the next rotation,
  not at the next record; the log-writer thread does not scan the directory
  and re-chmod every retained file once per log line.
- Symlink and multiply linked active, rotation, and lock paths are rejected.
  On Unix, every log-directory component is opened or created relative to a
  trusted directory descriptor and is never followed implicitly as a symlink;
  a symlinked component is followed only under the trust rule below. The
  directory is revalidated while holding the log lock, and file opens, identity
  checks, rotation, pruning, and permission repairs remain descriptor-relative,
  so pathname replacement cannot redirect them to an unrelated directory or
  file.
- A log-directory component that is a symlink (a Stow- or home-manager-managed
  `~/.local/share`, a symlinked home, an `XDG_DATA_HOME` under a linked
  directory) is followed only when it is trusted under the rule `sshd` applies
  with `StrictModes`. "Trusted user" means the effective uid of the process or
  root (uid 0). All of the following must hold:
  1. The link itself is owned by a trusted user (`lstat` of the link).
  2. The directory holding the link is owned by a trusted user and is not
     group- or other-writable, or it is group- or other-writable only with the
     sticky bit set (such as `/tmp`, mode `1777`), where rule 1 already keeps
     other users from removing or replacing the link.
  3. The directory the link resolves to is owned by a trusted user and is not
     group- or other-writable (mode `& 0o022 == 0`; the sticky bit does not
     exempt a target). This is checked with `fstat` on the opened target
     descriptor, not on a pathname. Directories between `/` and the target
     that are not themselves links are not checked, as for a path without
     links.

  The link text is read with `readlinkat` relative to the descriptor of its
  directory. An absolute target restarts the walk from `/`; a relative target
  continues from the link's directory. The target's own components are walked
  with these same rules, so a chain of links is accepted only when every link
  in it is, and at most 40 links are followed for one log directory. Directories
  are never created inside a link's target path: a link whose target does not
  exist is refused. Components after the link are opened, or created, relative
  to the validated target descriptor, so the rest of the walk keeps the
  descriptor guarantees above. The same rule applies when the directory is
  revalidated under the log lock, so a link or target that later stops meeting
  it fails the next write instead of being followed.

- Any other symlink in the log-directory path is refused before anything is
  created through it. The error names the link and its target, the check that
  failed with the offending owner uid or mode (for example
  `the link target has mode 0777`), or the target component that does not
  exist, and how to proceed: fix the owner or permissions (or create the
  missing target), or put the log on a path without that link with
  `--log-file`, `--log-dir`, or `AH_LOG_FILE`. `AH_LOG_FILE` is named because
  a daemon that `ah` starts on demand takes no log options from the command
  line but inherits the environment. A raw `Not a directory (os error 20)` is
  never the whole message, and a non-directory, non-link component is
  reported as such by name.
- On macOS, `/tmp`, `/var`, and `/etc` are root-owned links to `/private/tmp`,
  `/private/var`, and `/private/etc` that belong to the OS layout. Those
  prefixes, in the log path and in absolute link targets, are rewritten to
  `/private/...` instead of being followed as links, because `/private/tmp` is
  world-writable (sticky), which rule 3 would otherwise refuse as a link
  target.
- An existing oversized active file is moved to `.1` without truncation before
  new records are written. Normal numbered retention then applies.
- Cooperating Agent Harbor processes serialize writes and rotation for a shared
  log path.
- A bounded asynchronous queue keeps application threads nonblocking. Queue
  overflow drops are counted and reported on stderr when the guard shuts down
  (kept until a stderr reservation ends, see
  [A terminal another program draws on](#a-terminal-another-program-draws-on)).
- A single formatted event larger than the file limit is omitted instead of
  being split across rotations. The writer emits a bounded format-valid marker
  when one fits and reports the omission on stderr (kept until a stderr
  reservation ends).

Symlinked log directory scenarios:

- _Accepted:_ `~/.local/share` is a home-manager link owned by the user, in
  the user's `0755` home, to a `0755` directory the user owns. `ah` logs to
  `~/.local/share/agent-harbor/ah.log`, creating `agent-harbor/` inside the
  link's target.
- _Refused:_ `XDG_DATA_HOME=/srv/shared/data`, where `/srv/shared` is a link to
  the `0777` directory `/mnt/scratch`. `ah` exits non-zero before creating
  anything and stderr reads, in substance:

  ```text
  refusing symlink /srv/shared -> /mnt/scratch in the log directory path:
  the link target has mode 0777, so another user can replace the log
  directory inside it; fix the owner or permissions named above, or put the
  log on a path without this link (--log-file or --log-dir, or the
  AH_LOG_FILE environment variable, which an auto-started daemon inherits)
  ```

Library users can override the size and retained-file count with
`FileLoggingConfig` and `init_to_file_with_config`. They must retain the
returned `LoggingGuard` until shutdown so the nonblocking worker can drain.

### CLI Usage Examples

#### **TUI Applications (Always log to file)**

```bash
# Basic usage - logs to platform-standard location
./ah-tui

# Debug logging to default file location
./ah-tui --log-level debug

# Custom log file location
./ah-tui --log-dir /var/log --log-file ah-tui.log
```

#### **CLI Tools (Log to console by default)**

```bash
# Basic usage - console output with info level
./ah-cli command

# Debug logging to console
./ah-cli --log-level debug command

# Enable file logging
./ah-cli --log-file ah-cli.log command

# File logging with custom directory
./ah-cli --log-dir /tmp/logs --log-file debug.log command
```

#### **Servers/Daemons (Log to console by default)**

```bash
# Basic usage - console output
./ah-rest-server

# Enable file logging
./ah-rest-server --log-file server.log

# JSON logging for production
./ah-rest-server --log-file server.log --log-format json
```

### Implementation Requirements

All binaries MUST use the standardized logging initialization helpers from `ah_logging`:

#### For Basic CLI Tools (Console logging by default)

```rust
use ah_logging::CliLoggingArgs;
use clap::Parser;

#[derive(Parser)]
struct Args {
    #[command(flatten)]
    logging: CliLoggingArgs,

    // ... other args
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let _logging_guard = args.logging.init("my-binary", false)?;  // false = not a TUI binary
    // ... application logic
}
```

#### For TUI Applications (File logging by default)

```rust
use ah_logging::CliLoggingArgs;
use clap::Parser;

#[derive(Parser)]
struct Args {
    #[command(flatten)]
    logging: CliLoggingArgs,

    // ... other args
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let _logging_guard = args.logging.init("my-tui", true)?;  // true = TUI binary, always logs to file
    // ... application logic
}
```

#### For Advanced Control

```rust
use ah_logging::{CliLoggingArgs, CliLogLevel, LogFormat};
use clap::Parser;

#[derive(Parser)]
struct Args {
    /// Log level
    #[arg(long, default_value = "info")]
    log_level: CliLogLevel,

    /// Log to file instead of console
    #[arg(long)]
    log_to_file: bool,

    /// Log format
    #[arg(long, default_value = "plaintext")]
    log_format: LogFormat,

    // ... other args
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();

    let _logging_guard = if args.log_to_file {
        Some(ah_logging::init_to_standard_file(
            "my-binary",
            args.log_level.into(),
            args.log_format,
        )?)
    } else {
        ah_logging::init("my-binary", args.log_level.into(), args.log_format)?;
        None
    };

    // ... application logic
}
```

### Help Text Standards

CLI help text MUST follow these conventions:

```bash
$ binary --help
Usage: binary [OPTIONS] [ARGS...]

Options:
      --log-level <LEVEL>     Log verbosity level [default: info] [possible values: error, warn, info, debug, trace]
      --log-format <FORMAT>   Log output format [default: plaintext] [possible values: plaintext, json]
      --log-dir <DIR>         Directory for log files
      --log-file <FILE>       Log filename
```

### Environment Variable Integration

CLI arguments MUST work alongside `RUST_LOG` environment variable:

```bash
# CLI takes precedence over RUST_LOG
RUST_LOG=debug ./binary --log-level info  # Uses INFO level

# RUST_LOG provides component-specific control
./binary --log-level debug RUST_LOG=my_binary=trace,other_crate=off
```

### Testing Requirements

All binaries MUST include tests for logging configuration:

```rust
#[test]
fn test_log_level_parsing() {
    let args = vec!["--log-level", "debug"];
    let config = parse_args(args);
    assert!(matches!(config.log_level, CliLogLevel::Debug));
}

#[test]
fn test_file_logging() {
    let temp_dir = tempfile::tempdir().unwrap();
    let log_path = temp_dir.path().join("test.log");

    // Test that file logging creates the expected file
    let _logging_guard =
        init_to_file("test", Level::INFO, LogFormat::Plaintext, &log_path, None).unwrap();
    assert!(log_path.exists());
}
```

### Configuration File

```toml
log-level = "info"
log-format = "json"  # "json" or "plaintext"
log-file-sources = false  # Include file:line in development

[log-level-by-component]
ah_core = "debug"
ah_agents = "warn"
```

## Output Formats

### Text Format (Development)

```
2024-01-15T10:30:45Z INFO  ah_core::task_manager: Task launched task_id=123 user_id=user@example.com
```

### JSON Format (Production)

```json
{
  "timestamp": "2024-01-15T10:30:45Z",
  "level": "INFO",
  "target": "ah_core::task_manager",
  "fields": {
    "message": "Task launched",
    "task_id": "123",
    "user_id": "user@example.com"
  }
}
```

## Performance Considerations

### Compile-Time Optimizations

- `trace!` macros are compiled out in release builds
- Use `debug_assertions` to conditionally enable expensive logging

```rust
#[cfg(debug_assertions)]
trace!("Expensive trace: {}", expensive_computation());
```

### Runtime Optimizations

- Avoid string formatting in hot paths for disabled log levels
- Use structured fields instead of string interpolation when possible
- Consider log sampling for high-frequency operations

## Implementation Guidelines

### Initialization

Choose the log level and format from CLI arguments or configuration, then use centralized logging initialization:

```rust
use ah_domain_types::CliLogLevel;
use ah_logging::{init, Level, LogFormat};
use clap::Parser;

#[derive(Parser)]
struct Args {
    /// Log level
    #[arg(short, long, default_value = "info")]
    log_level: CliLogLevel,

    /// Log format
    #[arg(long, default_value = "plaintext")]
    format: LogFormat,
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    let args = Args::parse();

    // Convert CliLogLevel enum to tracing::Level
    let log_level = args.log_level.into();

    init("ah_cli", log_level, args.format)?;

    // ... application logic ...
}
```

For file-based logging:

```rust
use ah_logging::{init_to_file, Level, LogFormat};
use std::path::Path;

// Log to a specific file with JSON format
let log_path = Path::new("agent-harbor.log");
let _logging_guard = init_to_file("my-app", Level::INFO, LogFormat::Json, log_path, None)?;
```

For platform-specific standard log locations:

```rust
use ah_logging::{init_to_standard_file, Level, LogFormat};

// Log to platform-standard location (e.g., ~/Library/Logs/agent-harbor.log on macOS)
let _logging_guard = init_to_standard_file("my-app", Level::INFO, LogFormat::Plaintext)?;
```

For console output with default format:

```rust
use ah_logging::{init_plaintext, Level};

// Simple plaintext logging to console
init_plaintext("my-app", Level::INFO)?;
```

### Error Logging

When logging errors, include context:

```rust
match operation().await {
    Ok(result) => info!("Operation succeeded"),
    Err(e) => error!(error = %e, "Operation failed"),
}
```

#### The `error` field MUST carry the whole cause chain

`tracing`'s `%` sigil formats with the plain [`std::fmt::Display`] impl. That is
correct only for a LEAF error (`std::io::Error`, a `thiserror` variant whose
message interpolates its payload). For an [`anyhow::Error`] — the dominant error
type in this codebase — plain `Display` renders **only the outermost
`.context()` layer** and silently discards every cause beneath it. The alternate
Display (`{:#}`) is what renders `outermost: … : root cause`; see
<https://docs.rs/anyhow/latest/anyhow/struct.Error.html#display-representations>.

This is not cosmetic. It has produced two undiagnosable failures in this
repository: a WinFsp filesystem-host spawn failure that logged only
`spawning <path>\agentharborfs-winfsp-host.exe` with no OS error attached, and a
provider boundary that reported `Function not implemented` for what was actually
handle-table exhaustion. **Never rebuild an error from its own `Display`**
(`anyhow!("… {err}")`) either — that discards `err` as a source as well as
flattening whatever chain it already had; use `.context("…")` instead.

Prefer a single wrapper over per-call-site `format!`, so the rule has one
spelling and a leaf error type that later grows a `#[source]` cannot start
losing it silently. `crates/ah-cli/src/sandbox.rs`'s `ErrorChain` is the
reference implementation:

```rust
struct ErrorChain<'a, E: ?Sized>(&'a E);

impl<E: std::fmt::Display + ?Sized> std::fmt::Display for ErrorChain<'_, E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

// error = %ErrorChain(&err)   — full chain, allocation-free, safe for any error
```

The same rule applies when an error must be flattened into a `String`-carrying
error variant (`Error::provider(format!("{op}: {e:#}"))`), because that
conversion is the last point at which the cause still exists.

Redaction still wins where it applies: if an error can carry a credential, DSN,
or connection string, do not widen it — and prefer **omitting** the field to
redacting it, since `ah_logging::redact` returns the constant `"[REDACTED]"` and
therefore conveys nothing a missing field would not.

### Async Operation Logging

Use `#[instrument]` for async functions:

```rust
#[instrument(skip(config), fields(operation = "launch_agent"))]
async fn launch_agent(config: &Config) -> Result<(), Error> {
    info!("Launching agent");
    // ... implementation ...
    info!("Agent launched successfully");
}
```

## Testing Logging Behavior

### Unit Tests

Test that appropriate log messages are emitted:

```rust
#[test]
fn test_operation_logs() {
    let logs = capture_logs();
    operation().await;
    assert!(logs.contains("Operation completed"));
}
```

### Integration Tests

Verify log levels and formats in CI:

```rust
#[test]
fn test_release_logging() {
    // Ensure no trace logs in release
    #[cfg(not(debug_assertions))]
    assert!(!logs_contain_level("TRACE"));
}

#[test]
fn test_configurable_log_levels() {
    // Test that CLI log level arguments work correctly
    let args = vec!["--log-level", "debug"];
    let config = parse_args(args);
    assert!(matches!(config.log_level, CliLogLevel::Debug));

    // Test level conversion
    let level: Level = CliLogLevel::Debug.into();
    assert_eq!(level, Level::DEBUG);
}
```

## Migration Guide

### From println!/eprintln! Functions

Replace direct console output:

```rust
// Before
println!("Task {} started", task_id);

// After
info!(task_id = %task_id, "Task started");
```

### From log crate

Migrate from `log` to `tracing`:

```rust
// Before
log::info!("Task started");

// After
tracing::info!("Task started");
```

### From Custom Logging

Consolidate custom logging implementations to use the shared `ah_logging` crate.

## Enforcement

### CI Checks

- Lint rules ensure `println!` is not used in production code (with exceptions documented below)
- Build checks verify trace logs are compiled out in release
- Integration tests validate log output formats
- CLI tests verify log level configuration works correctly

### Code Review Guidelines

- Reviewers should check that appropriate log levels are used
- Sensitive data logging should be flagged
- Structured logging should be preferred over string formatting

### Exceptions and Escape Hatches

While `println!` and `eprintln!` are generally disallowed in production code, there are legitimate exceptions:

#### ✅ **CLI User Interface Output**

Commands that produce user-visible output (not logs) may use `println!`/`eprintln!`. Examples:

- `ah config get` - displays configuration values to stdout
- `ah health` - displays health check results to stdout
- `ah task get` - displays processed task content to stdout
- `ah agent start --output text-normalized` - displays agent output to stdout

These are **not logging** - they are the primary output of CLI commands that users expect to see.

#### ✅ **Test Code**

Test functions may use `println!`/`eprintln!` for debugging test failures. These are typically temporary and acceptable in test contexts.

#### ✅ **Error Messages for Critical Failures**

Before logging is initialized, `eprintln!` may be used to report initialization failures.

#### ❌ **What Still Requires Logging**

- Internal operation status (use `tracing::info!`/`tracing::debug!`)
- Error conditions (use `tracing::error!`/`tracing::warn!`)
- Performance metrics (use `tracing::info!`)
- Debug information (use `tracing::debug!`/`tracing::trace!`)

#### **Clippy Configuration**

The lint rule is configured in `clippy.toml`:

```toml
disallowed-methods = [
    # Prevent use of println!/eprintln! in production code - use tracing::info!/tracing::error! instead
    "std::io::_print",
    "std::io::_eprint"
]
```

To suppress the lint for legitimate CLI output, use `#[allow(clippy::disallowed_methods)]` on the specific function or module.
