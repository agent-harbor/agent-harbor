// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `ah agent followers slurp` command.
//!
//! This module tests:
//! - CLI parsing for slurp command
//! - Slurp output structure serialization
//! - Mock slurp execution with test fixtures

use ah_cli::agent::followers::{FollowersCommands, HostSlurpResult, SlurpOutput};
use ah_cli::{AgentCommands, Commands};
use ah_domain_types::OperatingSystem;
use std::path::PathBuf;

// =============================================================================
// CLI Parsing Tests
// =============================================================================

/// Tests that `ah agent followers slurp` parses with required path argument.
#[test]
fn test_cli_parsing_slurp_basic() {
    let args = vec![
        "ah",
        "agent",
        "followers",
        "slurp",
        "--all",
        "--path",
        "/var/log/app.log",
    ];

    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Followers { ref subcommand } => match subcommand {
                FollowersCommands::Slurp(slurp_args) => {
                    assert!(slurp_args.selectors.all);
                    assert_eq!(slurp_args.path, Some(PathBuf::from("/var/log/app.log")));
                    assert!(slurp_args.dest.is_none());
                    assert!(!slurp_args.json);
                }
                _ => panic!("Expected Slurp subcommand"),
            },
            _ => panic!("Expected Followers subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

/// Tests slurp command with destination directory.
#[test]
fn test_cli_parsing_slurp_with_dest() {
    let args = vec![
        "ah",
        "agent",
        "followers",
        "slurp",
        "--host",
        "linux-vm",
        "--path",
        "/var/log/syslog",
        "--dest",
        "/tmp/slurped",
    ];

    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Followers { ref subcommand } => match subcommand {
                FollowersCommands::Slurp(slurp_args) => {
                    assert_eq!(slurp_args.selectors.hosts, vec!["linux-vm"]);
                    assert_eq!(slurp_args.path, Some(PathBuf::from("/var/log/syslog")));
                    assert_eq!(slurp_args.dest, Some(PathBuf::from("/tmp/slurped")));
                }
                _ => panic!("Expected Slurp subcommand"),
            },
            _ => panic!("Expected Followers subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

/// Tests slurp command with JSON output flag.
#[test]
fn test_cli_parsing_slurp_with_json() {
    let args = vec![
        "ah",
        "agent",
        "followers",
        "slurp",
        "--tag",
        "os=linux",
        "--path",
        "./build/output",
        "--json",
    ];

    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Followers { ref subcommand } => match subcommand {
                FollowersCommands::Slurp(slurp_args) => {
                    assert_eq!(slurp_args.selectors.tags.len(), 1);
                    assert_eq!(slurp_args.selectors.tags[0].key, "os");
                    assert_eq!(slurp_args.selectors.tags[0].value, "linux");
                    assert!(slurp_args.json);
                }
                _ => panic!("Expected Slurp subcommand"),
            },
            _ => panic!("Expected Followers subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

/// Tests slurp command with multiple host selectors.
#[test]
fn test_cli_parsing_slurp_multiple_hosts() {
    let args = vec![
        "ah",
        "agent",
        "followers",
        "slurp",
        "--host",
        "linux-vm",
        "--host",
        "macos-vm",
        "--host",
        "windows-vm",
        "--path",
        "/app/logs",
    ];

    let cli = ah_cli::try_parse_on_ah_main_stack(args).unwrap();
    match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Followers { ref subcommand } => match subcommand {
                FollowersCommands::Slurp(slurp_args) => {
                    assert_eq!(
                        slurp_args.selectors.hosts,
                        vec!["linux-vm", "macos-vm", "windows-vm"]
                    );
                }
                _ => panic!("Expected Slurp subcommand"),
            },
            _ => panic!("Expected Followers subcommand"),
        },
        _ => panic!("Expected Agent command"),
    }
}

/// Tests that slurp without either `<FILESET>` or `--path` parses cleanly
/// at the clap layer (post-M28) and that the documented runtime guard in
/// `FollowersSlurpArgs::run` is the one that rejects the request.
///
/// Both `<FILESET>` (positional) and `--path` are intentionally
/// `Option<…>` in `FollowersSlurpArgs` — M28 moved the "either one is
/// required" rule from parse time to runtime so a single command can hold
/// the choice without clap's pre-validation conflicting with user
/// experience. The internal unit test
/// `test_slurp_path_or_fileset_required_at_runtime` in
/// `followers.rs::tests` records the parse-time contract; this end-to-end
/// test exercises the runtime guard.
#[test]
fn test_cli_parsing_slurp_requires_path() {
    let args = vec!["ah", "agent", "followers", "slurp", "--all"];

    // Parse-time MUST succeed under the M28 contract.
    let cli = ah_cli::try_parse_on_ah_main_stack(args).expect(
        "post-M28 slurp must parse without --path or <FILESET>; the runtime guard rejects later",
    );

    // Walk to the FollowersSlurpArgs and confirm the runtime guard is the
    // one that errors with the documented message.
    let slurp_args = match cli.command {
        Some(Commands::Agent { ref subcommand }) => match subcommand.as_ref() {
            AgentCommands::Followers { ref subcommand } => match subcommand {
                FollowersCommands::Slurp(args) => args.clone(),
                _ => panic!("expected Slurp subcommand"),
            },
            _ => panic!("expected Followers subcommand"),
        },
        _ => panic!("expected Agent command"),
    };

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread runtime");
    let run_err = runtime
        .block_on(slurp_args.run())
        .expect_err("slurp.run() must reject when both fileset and --path are absent");
    let message = format!("{run_err}");
    assert!(
        message.contains("slurp requires either a <FILESET> argument or --path"),
        "expected the documented runtime guard message, got: {message}"
    );
}

// =============================================================================
// Output Serialization Tests
// =============================================================================

/// Tests HostSlurpResult serialization for successful fetch.
#[test]
fn test_host_slurp_result_success_serialization() {
    let result = HostSlurpResult {
        host: "linux-vm".to_string(),
        os: OperatingSystem::Linux,
        success: true,
        local_dest: PathBuf::from("/tmp/slurped/linux-vm"),
        checksums: std::collections::BTreeMap::new(),
        files_fetched: None,
        bytes_fetched: Some(4096),
        duration_ms: Some(250),
        error: None,
    };

    let json = serde_json::to_string(&result).unwrap();

    // Verify kebab-case field names
    assert!(json.contains("\"host\":\"linux-vm\""));
    assert!(json.contains("\"os\":\"linux\""));
    assert!(json.contains("\"success\":true"));
    assert!(json.contains("\"local-dest\":"));
    assert!(json.contains("\"bytes-fetched\":4096"));
    assert!(json.contains("\"duration-ms\":250"));
    // error should be omitted when None
    assert!(!json.contains("\"error\""));

    // Verify round-trip deserialization
    let parsed: HostSlurpResult = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.host, "linux-vm");
    assert!(parsed.success);
    assert_eq!(parsed.bytes_fetched, Some(4096));
    assert!(parsed.error.is_none());
}

/// Tests HostSlurpResult serialization for failed fetch.
#[test]
fn test_host_slurp_result_failure_serialization() {
    let result = HostSlurpResult {
        host: "unreachable-vm".to_string(),
        os: OperatingSystem::Macos,
        success: false,
        local_dest: PathBuf::from("/tmp/slurped/unreachable-vm"),
        checksums: std::collections::BTreeMap::new(),
        files_fetched: None,
        bytes_fetched: None,
        duration_ms: Some(5000),
        error: Some("scp exit code 255: Connection timed out".to_string()),
    };

    let json = serde_json::to_string(&result).unwrap();

    assert!(json.contains("\"success\":false"));
    assert!(json.contains("\"error\":"));
    assert!(json.contains("Connection timed out"));
    // bytes_fetched should be omitted when None
    assert!(!json.contains("\"bytes-fetched\""));

    let parsed: HostSlurpResult = serde_json::from_str(&json).unwrap();
    assert!(!parsed.success);
    assert!(parsed.error.is_some());
}

/// Tests SlurpOutput serialization with mixed results.
#[test]
fn test_slurp_output_mixed_results_serialization() {
    let output = SlurpOutput {
        success: false,
        fileset: String::new(),
        source_path: PathBuf::from("/var/log/application.log"),
        dest_path: PathBuf::from("/tmp/collected-logs"),
        results: vec![
            HostSlurpResult {
                host: "linux-vm".to_string(),
                os: OperatingSystem::Linux,
                success: true,
                local_dest: PathBuf::from("/tmp/collected-logs/linux-vm"),
                checksums: std::collections::BTreeMap::new(),
                files_fetched: None,
                bytes_fetched: Some(8192),
                duration_ms: Some(150),
                error: None,
            },
            HostSlurpResult {
                host: "macos-vm".to_string(),
                os: OperatingSystem::Macos,
                success: true,
                local_dest: PathBuf::from("/tmp/collected-logs/macos-vm"),
                checksums: std::collections::BTreeMap::new(),
                files_fetched: None,
                bytes_fetched: Some(4096),
                duration_ms: Some(200),
                error: None,
            },
            HostSlurpResult {
                host: "windows-vm".to_string(),
                os: OperatingSystem::Windows,
                success: false,
                local_dest: PathBuf::from("/tmp/collected-logs/windows-vm"),
                checksums: std::collections::BTreeMap::new(),
                files_fetched: None,
                bytes_fetched: None,
                duration_ms: Some(100),
                error: Some("Permission denied".to_string()),
            },
        ],
        hosts_succeeded: 2,
        hosts_failed: 1,
    };

    let json = serde_json::to_string_pretty(&output).unwrap();

    // Verify top-level fields
    assert!(json.contains("\"success\": false"));
    assert!(json.contains("\"source-path\":"));
    assert!(json.contains("\"dest-path\":"));
    assert!(json.contains("\"hosts-succeeded\": 2"));
    assert!(json.contains("\"hosts-failed\": 1"));
    assert!(json.contains("\"results\":"));

    // Verify round-trip
    let parsed: SlurpOutput = serde_json::from_str(&json).unwrap();
    assert!(!parsed.success);
    assert_eq!(parsed.hosts_succeeded, 2);
    assert_eq!(parsed.hosts_failed, 1);
    assert_eq!(parsed.results.len(), 3);

    // Verify individual results
    assert!(parsed.results[0].success);
    assert!(parsed.results[1].success);
    assert!(!parsed.results[2].success);
}

/// Tests SlurpOutput serialization with all successes.
#[test]
fn test_slurp_output_all_success_serialization() {
    let output = SlurpOutput {
        success: true,
        fileset: String::new(),
        source_path: PathBuf::from("./build/artifacts"),
        dest_path: PathBuf::from("."),
        results: vec![HostSlurpResult {
            host: "builder-1".to_string(),
            os: OperatingSystem::Linux,
            success: true,
            local_dest: PathBuf::from("./builder-1"),
            checksums: std::collections::BTreeMap::new(),
            files_fetched: None,
            bytes_fetched: Some(1024),
            duration_ms: Some(50),
            error: None,
        }],
        hosts_succeeded: 1,
        hosts_failed: 0,
    };

    let json = serde_json::to_string(&output).unwrap();
    assert!(json.contains("\"success\":true"));
    assert!(json.contains("\"hosts-succeeded\":1"));
    assert!(json.contains("\"hosts-failed\":0"));

    let parsed: SlurpOutput = serde_json::from_str(&json).unwrap();
    assert!(parsed.success);
}

/// Tests SlurpOutput serialization with all failures.
#[test]
fn test_slurp_output_all_failure_serialization() {
    let output = SlurpOutput {
        success: false,
        fileset: String::new(),
        source_path: PathBuf::from("/nonexistent/path"),
        dest_path: PathBuf::from("/tmp/dest"),
        results: vec![
            HostSlurpResult {
                host: "offline-1".to_string(),
                os: OperatingSystem::Linux,
                success: false,
                local_dest: PathBuf::from("/tmp/dest/offline-1"),
                checksums: std::collections::BTreeMap::new(),
                files_fetched: None,
                bytes_fetched: None,
                duration_ms: Some(30000),
                error: Some("Connection refused".to_string()),
            },
            HostSlurpResult {
                host: "offline-2".to_string(),
                os: OperatingSystem::Macos,
                success: false,
                local_dest: PathBuf::from("/tmp/dest/offline-2"),
                checksums: std::collections::BTreeMap::new(),
                files_fetched: None,
                bytes_fetched: None,
                duration_ms: Some(30000),
                error: Some("Connection refused".to_string()),
            },
        ],
        hosts_succeeded: 0,
        hosts_failed: 2,
    };

    let json = serde_json::to_string(&output).unwrap();
    let parsed: SlurpOutput = serde_json::from_str(&json).unwrap();

    assert!(!parsed.success);
    assert_eq!(parsed.hosts_succeeded, 0);
    assert_eq!(parsed.hosts_failed, 2);
    assert!(parsed.results.iter().all(|r| !r.success));
}

// =============================================================================
// JSON Output Format Tests (for programmatic consumption)
// =============================================================================

/// Tests that JSON output can be parsed by common tools.
///
/// This test ensures the JSON output format is stable and parseable
/// by tools like jq, Python's json module, etc.
#[test]
fn test_slurp_output_json_format_stability() {
    let output = SlurpOutput {
        success: true,
        fileset: String::new(),
        source_path: PathBuf::from("/path/to/source"),
        dest_path: PathBuf::from("/path/to/dest"),
        results: vec![HostSlurpResult {
            host: "test-host".to_string(),
            os: OperatingSystem::Linux,
            success: true,
            local_dest: PathBuf::from("/path/to/dest/test-host"),
            checksums: std::collections::BTreeMap::new(),
            files_fetched: None,
            bytes_fetched: Some(0),
            duration_ms: Some(0),
            error: None,
        }],
        hosts_succeeded: 1,
        hosts_failed: 0,
    };

    // Serialize to JSON
    let json = serde_json::to_string(&output).unwrap();

    // Parse as generic JSON value
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();

    // Verify it's an object with expected top-level keys
    assert!(value.is_object());
    let obj = value.as_object().unwrap();

    assert!(obj.contains_key("success"));
    assert!(obj.contains_key("source-path"));
    assert!(obj.contains_key("dest-path"));
    assert!(obj.contains_key("results"));
    assert!(obj.contains_key("hosts-succeeded"));
    assert!(obj.contains_key("hosts-failed"));

    // Verify results is an array
    assert!(obj["results"].is_array());
    let results = obj["results"].as_array().unwrap();
    assert_eq!(results.len(), 1);

    // Verify result item structure
    let result_item = results[0].as_object().unwrap();
    assert!(result_item.contains_key("host"));
    assert!(result_item.contains_key("os"));
    assert!(result_item.contains_key("success"));
    assert!(result_item.contains_key("local-dest"));
}
