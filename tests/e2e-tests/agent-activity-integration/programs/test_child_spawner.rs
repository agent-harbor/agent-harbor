// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! P6: test-child-spawner - A test program that spawns child processes
//!
//! This program spawns configurable child processes for testing indirect child process
//! capture in command tracing. It supports recursive child spawning for testing
//! process tree capture at various depths.
//!
//! # Usage
//!
//! ```bash
//! test-child-spawner [--children N] [--depth N] [--child-cmd CMD]
//! ```
//!
//! # Arguments
//!
//! - `--children N`: Number of child processes to spawn (default: 1)
//! - `--depth N`: Recursion depth for child spawning (default: 1)
//!   - depth=1: spawn direct children only
//!   - depth=2: children spawn grandchildren
//!   - etc.
//! - `--child-cmd CMD`: Command to run in each child (default: "true")
//!   - Shell-like syntax supported (arguments separated by spaces)
//!   - Example: "test-output --stdout hello"
//!
//! # Output
//!
//! Prints spawn/completion messages for trace verification:
//! ```
//! [parent:12345] spawning 3 children with depth 2
//! [parent:12345] spawned child 1 (pid 12346)
//! [parent:12345] spawned child 2 (pid 12347)
//! [parent:12345] spawned child 3 (pid 12348)
//! [parent:12345] child 1 (pid 12346) exited with status 0
//! [parent:12345] child 2 (pid 12347) exited with status 0
//! [parent:12345] child 3 (pid 12348) exited with status 0
//! [parent:12345] all children completed
//! ```

use std::io::{self, Write};
use std::process::{Command, ExitCode, Stdio};

use clap::Parser;

/// A test program that spawns child processes for testing indirect process capture.
///
/// Used for testing:
/// - Indirect child process capture in command tracing
/// - Process tree traversal and reporting
/// - Nested process spawning
#[derive(Parser, Debug)]
#[command(name = "test-child-spawner")]
#[command(about = "Spawn child processes for testing indirect process capture")]
struct Args {
    /// Number of child processes to spawn (default: 1)
    #[arg(long, default_value = "1")]
    children: usize,

    /// Recursion depth for child spawning (default: 1)
    /// - depth=1: spawn direct children only
    /// - depth=2: children spawn grandchildren, etc.
    #[arg(long, default_value = "1")]
    depth: usize,

    /// Command to run in each child (default: "true")
    /// Use shell-like syntax with space-separated arguments
    /// Example: "test-output --stdout hello"
    #[arg(long, default_value = "true")]
    child_cmd: String,
}

/// Parse a command string into program and arguments
/// Simple space-based splitting (does not handle quotes)
fn parse_command(cmd: &str) -> (&str, Vec<&str>) {
    let parts: Vec<&str> = cmd.split_whitespace().collect();
    if parts.is_empty() {
        ("true", vec![])
    } else {
        (parts[0], parts[1..].to_vec())
    }
}

/// Log a message with the current process info
fn log(stderr: &mut impl Write, msg: &str) {
    let pid = std::process::id();
    let _ = writeln!(stderr, "[parent:{}] {}", pid, msg);
    let _ = stderr.flush();
}

fn main() -> ExitCode {
    let args = Args::parse();

    let stderr = io::stderr();
    let mut stderr_handle = stderr.lock();

    let pid = std::process::id();

    // Log what we're about to do
    log(
        &mut stderr_handle,
        &format!(
            "spawning {} children with depth {}",
            args.children, args.depth
        ),
    );

    // Parse the child command once
    let (program, cmd_args) = parse_command(&args.child_cmd);

    // Spawn children sequentially (spawn one, wait for completion, then spawn next)
    // This ensures deterministic ordering in UI snapshots
    let mut all_success = true;
    for i in 0..args.children {
        let child_num = i + 1;

        // Build the child command
        let mut cmd = if args.depth > 1 {
            // Recursive: spawn test-child-spawner with depth-1
            let current_exe = match std::env::current_exe() {
                Ok(exe) => exe,
                Err(e) => {
                    let _ = writeln!(
                        stderr_handle,
                        "[parent:{}] failed to get current executable: {}",
                        pid, e
                    );
                    return ExitCode::from(1);
                }
            };

            let mut cmd = Command::new(&current_exe);
            cmd.arg("--children")
                .arg(args.children.to_string())
                .arg("--depth")
                .arg((args.depth - 1).to_string())
                .arg("--child-cmd")
                .arg(&args.child_cmd);
            cmd
        } else {
            // Base case: run the actual child command
            let mut cmd = Command::new(program);
            cmd.args(&cmd_args);
            cmd
        };

        // Inherit stdout/stderr so output is captured by tracing
        cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());

        // Spawn and immediately wait for the child (sequential execution)
        match cmd.spawn() {
            Ok(mut child) => {
                let child_pid = child.id();
                log(
                    &mut stderr_handle,
                    &format!("spawned child {} (pid {})", child_num, child_pid),
                );

                // Wait for this child to complete before spawning the next
                match child.wait() {
                    Ok(status) => {
                        let exit_code = status.code().unwrap_or(-1);
                        log(
                            &mut stderr_handle,
                            &format!(
                                "child {} (pid {}) exited with status {}",
                                child_num, child_pid, exit_code
                            ),
                        );
                        if !status.success() {
                            all_success = false;
                        }
                    }
                    Err(e) => {
                        let _ = writeln!(
                            stderr_handle,
                            "[parent:{}] failed to wait for child {} (pid {}): {}",
                            pid, child_num, child_pid, e
                        );
                        all_success = false;
                    }
                }
            }
            Err(e) => {
                let _ = writeln!(
                    stderr_handle,
                    "[parent:{}] failed to spawn child {}: {}",
                    pid, child_num, e
                );
                // Continue trying to spawn remaining children
            }
        }
    }

    log(&mut stderr_handle, "all children completed");

    if all_success {
        ExitCode::from(0)
    } else {
        ExitCode::from(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_command_simple() {
        let (prog, args) = parse_command("true");
        assert_eq!(prog, "true");
        assert!(args.is_empty());
    }

    #[test]
    fn test_parse_command_with_args() {
        let (prog, args) = parse_command("test-output --stdout hello --exit-code 0");
        assert_eq!(prog, "test-output");
        assert_eq!(args, vec!["--stdout", "hello", "--exit-code", "0"]);
    }

    #[test]
    fn test_parse_command_extra_spaces() {
        let (prog, args) = parse_command("  echo   hello   world  ");
        assert_eq!(prog, "echo");
        assert_eq!(args, vec!["hello", "world"]);
    }

    #[test]
    fn test_parse_command_empty() {
        let (prog, args) = parse_command("");
        assert_eq!(prog, "true");
        assert!(args.is_empty());
    }

    #[test]
    fn test_args_default_values() {
        let args = Args::parse_from(["test-child-spawner"]);
        assert_eq!(args.children, 1);
        assert_eq!(args.depth, 1);
        assert_eq!(args.child_cmd, "true");
    }

    #[test]
    fn test_args_custom_values() {
        let args = Args::parse_from([
            "test-child-spawner",
            "--children",
            "3",
            "--depth",
            "2",
            "--child-cmd",
            "test-output --stdout hello",
        ]);
        assert_eq!(args.children, 3);
        assert_eq!(args.depth, 2);
        assert_eq!(args.child_cmd, "test-output --stdout hello");
    }
}
