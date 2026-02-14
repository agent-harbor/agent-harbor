// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared utilities for terminal multiplexer implementations

use tracing::{debug, instrument};

/// Wrap a command with PATH and optional environment variables for execution in bash
///
/// Many terminal multiplexers require explicit PATH propagation when executing commands
/// via command-line flags. This helper ensures the command runs with the current PATH
/// environment and any additional environment variables specified.
///
/// # Arguments
///
/// * `cmd` - The command to wrap
/// * `env` - Optional slice of environment variable key-value pairs to set
///
/// # Returns
///
/// A bash command string with PATH and environment variables properly set
///
/// # Example
///
/// ```rust,ignore
/// use ah_mux::utils::build_env_wrapped_command;
///
/// let cmd = build_env_wrapped_command("echo hello", None);
/// // Returns: "env PATH=/usr/bin:... bash -c 'echo hello'"
///
/// let cmd = build_env_wrapped_command("echo hello", Some(&[("MY_VAR", "value")]));
/// // Returns: "env PATH=/usr/bin:... MY_VAR=value bash -c 'echo hello'"
/// ```
#[instrument(skip(env))]
pub fn build_env_wrapped_command(cmd: &str, env: Option<&[(&str, &str)]>) -> String {
    let path = std::env::var("PATH").unwrap_or_default();
    // Escape spaces with backslash so bash sees a single PATH element.
    // Using "\\s" is not shell escaping and breaks paths like "Program Files".
    let escaped_path = path.replace(' ', "\\ ");
    debug!("Wrapping command with PATH environment");

    // Build the env command with PATH and any additional environment variables
    let mut env_vars = vec![format!("PATH={}", escaped_path)];

    if let Some(env_slice) = env {
        if !env_slice.is_empty() {
            debug!("Adding environment variables: {:?}", env_slice);
            for (k, v) in env_slice {
                env_vars.push(format!("{}={}", k, v));
            }
        }
    }

    let env_string = env_vars.join(" ");
    debug!(
        "Wrapping command with environment: PATH + {} additional vars",
        env.map(|e| e.len()).unwrap_or(0)
    );

    format!("env {} bash -c '{}'", env_string, cmd)
}

/// Sanitize command arguments for logging by replacing PATH values with placeholders
///
/// This function replaces actual PATH values with $PATH placeholder for cleaner logging
/// while preserving the structure of the command for debugging purposes.
///
/// # Arguments
///
/// * `args` - Command arguments to sanitize
///
/// # Returns
///
/// A vector of sanitized argument strings suitable for logging
pub fn sanitize_args_for_logging(args: &[&str]) -> Vec<String> {
    args.iter()
        .map(|&arg| {
            if arg.starts_with("env PATH=") || arg.starts_with("env ") && arg.contains("PATH=") {
                // Replace the actual PATH value with $PATH placeholder
                let after_equals = arg.find('=').map(|i| &arg[i + 1..]).unwrap_or("");
                if let Some(bash_pos) = after_equals.find(" bash ") {
                    format!("env PATH=$PATH {}", &after_equals[bash_pos..])
                } else {
                    "env PATH=$PATH bash -c '...'".to_string()
                }
            } else {
                arg.to_string()
            }
        })
        .collect()
}

/// Sanitize a Command struct for logging by replacing PATH values with placeholders
///
/// This is a convenience wrapper around `sanitize_args_for_logging` that works with
/// `std::process::Command` structs, extracting the program and arguments and formatting
/// them for logging.
///
/// # Arguments
///
/// * `cmd` - The Command struct to sanitize
///
/// # Returns
///
/// A formatted string suitable for logging, with PATH values replaced
///
/// # Example
///
/// ```rust,ignore
/// use std::process::Command;
/// use ah_mux::utils::sanitize_command_for_logging;
///
/// let mut cmd = Command::new("wezterm");
/// cmd.arg("cli").arg("--prefer-mux");
/// let sanitized = sanitize_command_for_logging(&cmd);
/// // Returns: "\"wezterm\" [\"cli\", \"--prefer-mux\"]"
/// ```
pub fn sanitize_command_for_logging(cmd: &std::process::Command) -> String {
    let program = cmd.get_program().to_string_lossy();
    let args: Vec<String> = cmd
        .get_args()
        .map(|arg| {
            let arg_str = arg.to_string_lossy();
            if arg_str.starts_with("env PATH=") {
                // Replace the actual PATH value with $PATH placeholder
                let after_equals = arg_str.find('=').map(|i| &arg_str[i + 1..]).unwrap_or("");
                if let Some(bash_pos) = after_equals.find(" bash ") {
                    format!("env PATH=$PATH {}", &after_equals[bash_pos..])
                } else {
                    "env PATH=$PATH bash -c '...'".to_string()
                }
            } else {
                arg_str.to_string()
            }
        })
        .collect();

    format!("{:?} {:?}", program, args)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test basic command wrapping with PATH
    #[test]
    fn test_build_env_wrapped_command_basic() {
        let original_path = std::env::var("PATH").unwrap_or_default();
        let escaped_path = original_path.replace(' ', "\\ ");

        let cmd = "echo hello";
        let wrapped = build_env_wrapped_command(cmd, None);

        assert!(
            wrapped.contains(&escaped_path),
            "Wrapped command should contain PATH"
        );
        assert!(
            wrapped.contains("bash -c"),
            "Wrapped command should use bash -c"
        );
        assert!(
            wrapped.contains(cmd),
            "Wrapped command should contain original command"
        );

        let expected_format = format!("env PATH={} bash -c '{}'", escaped_path, cmd);
        assert_eq!(wrapped, expected_format);
    }

    /// Test command wrapping with environment variables
    #[test]
    fn test_build_env_wrapped_command_with_env() {
        let original_path = std::env::var("PATH").unwrap_or_default();
        let escaped_path = original_path.replace(' ', "\\ ");

        let cmd = "echo $MY_VAR";
        let env_vars = [("MY_VAR", "test_value"), ("ANOTHER", "value2")];
        let wrapped = build_env_wrapped_command(cmd, Some(&env_vars));

        assert!(
            wrapped.contains(&escaped_path),
            "Wrapped command should contain PATH"
        );
        assert!(
            wrapped.contains("MY_VAR=test_value"),
            "Wrapped command should contain MY_VAR"
        );
        assert!(
            wrapped.contains("ANOTHER=value2"),
            "Wrapped command should contain ANOTHER"
        );
        assert!(
            wrapped.contains("bash -c"),
            "Wrapped command should use bash -c"
        );
        assert!(
            wrapped.contains(cmd),
            "Wrapped command should contain original command"
        );

        let expected_format = format!(
            "env PATH={} MY_VAR=test_value ANOTHER=value2 bash -c '{}'",
            escaped_path, cmd
        );
        assert_eq!(wrapped, expected_format);
    }

    /// Test command wrapping with empty environment variables slice
    #[test]
    fn test_build_env_wrapped_command_empty_env() {
        let original_path = std::env::var("PATH").unwrap_or_default();
        let escaped_path = original_path.replace(' ', "\\ ");

        let cmd = "ls -la";
        let wrapped = build_env_wrapped_command(cmd, Some(&[]));

        // Should behave the same as None
        let expected = format!("env PATH={} bash -c '{}'", escaped_path, cmd);
        assert_eq!(wrapped, expected);
    }

    /// Test command wrapping with special characters
    #[test]
    fn test_build_env_wrapped_command_special_chars() {
        let cmd = "echo 'hello world' && ls -la";
        let wrapped = build_env_wrapped_command(cmd, None);

        assert!(
            wrapped.contains(cmd),
            "Should preserve command with special characters"
        );
        assert!(
            wrapped.starts_with("env PATH="),
            "Should start with env PATH="
        );
        assert!(wrapped.contains("bash -c"), "Should use bash -c wrapper");
    }

    /// Test sanitization of command arguments for logging
    #[test]
    fn test_sanitize_args_for_logging() {
        let args = vec![
            "--command",
            "env PATH=/usr/local/bin:/usr/bin:/bin bash -c 'echo test'",
            "--title",
            "test",
        ];

        let sanitized = sanitize_args_for_logging(&args);

        assert_eq!(sanitized[0], "--command");
        assert!(
            sanitized[1].contains("PATH=$PATH"),
            "PATH value should be replaced"
        );
        assert!(
            !sanitized[1].contains("/usr/local/bin"),
            "Actual PATH should be removed"
        );
        assert_eq!(sanitized[2], "--title");
        assert_eq!(sanitized[3], "test");
    }

    /// Test sanitization with various PATH formats
    #[test]
    fn test_sanitize_args_various_formats() {
        let args = vec![
            "env PATH=/usr/bin:/bin bash -c 'test'",
            "env PATH=/path/with spaces/bin bash -c 'test'",
            "regular argument",
            "env OTHER=value PATH=/usr/bin bash -c 'test'",
        ];

        let sanitized = sanitize_args_for_logging(&args);

        // First arg should be sanitized
        assert!(sanitized[0].contains("PATH=$PATH"));
        // Second arg should be sanitized
        assert!(sanitized[1].contains("PATH=$PATH"));
        // Third arg should remain unchanged
        assert_eq!(sanitized[2], "regular argument");
        // Fourth arg should be sanitized
        assert!(sanitized[3].contains("PATH=$PATH"));
    }
}
