// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests for configuration types.
//!
//! These tests verify serde serialization/deserialization roundtrips,
//! configuration validation, and helper methods.

use ah_domain_types::{OperatingSystem, Tag};
use ah_remote_exec::{AuthMethod, RemoteHost, RetryConfig, SshConfig};
use std::path::PathBuf;
use std::time::Duration;

/// Test that AuthMethod::KeyFile serializes and deserializes correctly.
#[test]
fn test_auth_method_key_file_serde() {
    let auth = AuthMethod::KeyFile {
        path: PathBuf::from("/home/user/.ssh/id_ed25519"),
    };

    let json = serde_json::to_string(&auth).expect("serialize failed");
    let parsed: AuthMethod = serde_json::from_str(&json).expect("deserialize failed");

    assert_eq!(auth, parsed);
    assert!(json.contains("key-file"));
    assert!(json.contains("id_ed25519"));
}

/// Test that AuthMethod::Password serializes and deserializes correctly.
#[test]
fn test_auth_method_password_serde() {
    let auth = AuthMethod::Password {
        password: "secret123".to_string(),
    };

    let json = serde_json::to_string(&auth).expect("serialize failed");
    let parsed: AuthMethod = serde_json::from_str(&json).expect("deserialize failed");

    assert_eq!(auth, parsed);
    assert!(json.contains("password"));
    assert!(json.contains("secret123"));
}

/// Test that AuthMethod::Agent serializes and deserializes correctly.
#[test]
fn test_auth_method_agent_serde() {
    let auth = AuthMethod::Agent;

    let json = serde_json::to_string(&auth).expect("serialize failed");
    let parsed: AuthMethod = serde_json::from_str(&json).expect("deserialize failed");

    assert_eq!(auth, parsed);
    assert!(json.contains("agent"));
}

/// Test that all AuthMethod variants can be deserialized from JSON.
#[test]
fn test_auth_method_from_json() {
    // Key file
    let json = r#"{"type":"key-file","path":"/path/to/key"}"#;
    let auth: AuthMethod = serde_json::from_str(json).expect("deserialize failed");
    assert!(matches!(auth, AuthMethod::KeyFile { .. }));

    // Password
    let json = r#"{"type":"password","password":"secret"}"#;
    let auth: AuthMethod = serde_json::from_str(json).expect("deserialize failed");
    assert!(matches!(auth, AuthMethod::Password { .. }));

    // Agent
    let json = r#"{"type":"agent"}"#;
    let auth: AuthMethod = serde_json::from_str(json).expect("deserialize failed");
    assert!(matches!(auth, AuthMethod::Agent));
}

/// Test AuthMethod helper methods.
#[test]
fn test_auth_method_helpers() {
    let key_auth = AuthMethod::key_file("/path/to/key");
    assert!(!key_auth.requires_sshpass());
    assert_eq!(key_auth.key_path(), Some(&PathBuf::from("/path/to/key")));
    assert_eq!(key_auth.password_value(), None);

    let pwd_auth = AuthMethod::password("secret");
    assert!(pwd_auth.requires_sshpass());
    assert_eq!(pwd_auth.key_path(), None);
    assert_eq!(pwd_auth.password_value(), Some("secret"));

    let agent_auth = AuthMethod::agent();
    assert!(!agent_auth.requires_sshpass());
    assert_eq!(agent_auth.key_path(), None);
    assert_eq!(agent_auth.password_value(), None);
}

/// Test RemoteHost serde roundtrip with key file auth.
#[test]
fn test_remote_host_key_file_serde() {
    let host = RemoteHost::with_key_file(
        "server.example.com",
        "admin",
        "/home/admin/.ssh/id_ed25519",
        OperatingSystem::Linux,
    )
    .with_port(2222)
    .with_tag("env", "production")
    .with_tag("role", "web");

    let json = serde_json::to_string_pretty(&host).expect("serialize failed");
    let parsed: RemoteHost = serde_json::from_str(&json).expect("deserialize failed");

    assert_eq!(host.host, parsed.host);
    assert_eq!(host.port, parsed.port);
    assert_eq!(host.username, parsed.username);
    assert_eq!(host.auth, parsed.auth);
    assert_eq!(host.os, parsed.os);
    assert_eq!(host.tags.len(), parsed.tags.len());
}

/// Test RemoteHost serde roundtrip with password auth.
#[test]
fn test_remote_host_password_serde() {
    let host =
        RemoteHost::with_password("192.168.1.100", "root", "admin123", OperatingSystem::Macos);

    let json = serde_json::to_string(&host).expect("serialize failed");
    let parsed: RemoteHost = serde_json::from_str(&json).expect("deserialize failed");

    assert_eq!(host.host, parsed.host);
    assert_eq!(host.username, parsed.username);
    assert_eq!(host.os, parsed.os);
    assert!(matches!(parsed.auth, AuthMethod::Password { .. }));
}

/// Test RemoteHost serde roundtrip with agent auth.
#[test]
fn test_remote_host_agent_serde() {
    let host = RemoteHost::with_agent("workstation", "user", OperatingSystem::Windows);

    let json = serde_json::to_string(&host).expect("serialize failed");
    let parsed: RemoteHost = serde_json::from_str(&json).expect("deserialize failed");

    assert_eq!(host.host, parsed.host);
    assert_eq!(host.os, parsed.os);
    assert!(matches!(parsed.auth, AuthMethod::Agent));
}

/// Test RemoteHost default port.
#[test]
fn test_remote_host_default_port() {
    let host = RemoteHost::with_agent("localhost", "user", OperatingSystem::Linux);
    assert_eq!(host.port, 22);
}

/// Test RemoteHost connection strings.
#[test]
fn test_remote_host_connection_strings() {
    let host = RemoteHost::with_agent("server.example.com", "admin", OperatingSystem::Linux)
        .with_port(2222);

    assert_eq!(host.connection_string(), "admin@server.example.com");
    assert_eq!(
        host.full_connection_string(),
        "admin@server.example.com:2222"
    );
}

/// Test RemoteHost tag operations.
#[test]
fn test_remote_host_tags() {
    let host = RemoteHost::with_agent("localhost", "user", OperatingSystem::Linux)
        .with_tag("environment", "test")
        .with_tag("role", "worker")
        .with_tags(vec![Tag {
            key: "region".to_string(),
            value: "us-west".to_string(),
        }]);

    assert!(host.has_tag("environment", "test"));
    assert!(host.has_tag("role", "worker"));
    assert!(host.has_tag("region", "us-west"));
    assert!(!host.has_tag("environment", "prod"));
    assert!(!host.has_tag("unknown", "value"));

    assert_eq!(host.get_tag("environment"), Some("test"));
    assert_eq!(host.get_tag("role"), Some("worker"));
    assert_eq!(host.get_tag("unknown"), None);
}

/// Test RetryConfig defaults.
#[test]
fn test_retry_config_defaults() {
    let config = RetryConfig::default();

    assert_eq!(config.max_attempts, 3);
    assert_eq!(config.backoff, Duration::from_millis(2000));
    assert!(!config.exponential_backoff);
}

/// Test RetryConfig serde roundtrip.
#[test]
fn test_retry_config_serde() {
    let config = RetryConfig {
        max_attempts: 5,
        backoff: Duration::from_secs(3),
        exponential_backoff: true,
        max_backoff: Duration::from_secs(60),
    };

    let json = serde_json::to_string(&config).expect("serialize failed");
    let parsed: RetryConfig = serde_json::from_str(&json).expect("deserialize failed");

    assert_eq!(config.max_attempts, parsed.max_attempts);
    assert_eq!(config.backoff, parsed.backoff);
    assert_eq!(config.exponential_backoff, parsed.exponential_backoff);
}

/// Test RetryConfig delay calculation without exponential backoff.
#[test]
fn test_retry_config_delay_linear() {
    let config = RetryConfig {
        max_attempts: 5,
        backoff: Duration::from_secs(2),
        exponential_backoff: false,
        max_backoff: Duration::from_secs(60),
    };

    // All attempts should use the same delay.
    assert_eq!(config.delay_for_attempt(1), Duration::from_secs(2));
    assert_eq!(config.delay_for_attempt(2), Duration::from_secs(2));
    assert_eq!(config.delay_for_attempt(5), Duration::from_secs(2));
}

/// Test RetryConfig delay calculation with exponential backoff.
#[test]
fn test_retry_config_delay_exponential() {
    let config = RetryConfig {
        max_attempts: 5,
        backoff: Duration::from_secs(1),
        exponential_backoff: true,
        max_backoff: Duration::from_secs(16),
    };

    // First attempt uses base delay.
    assert_eq!(config.delay_for_attempt(1), Duration::from_secs(1));

    // Subsequent attempts double the delay.
    assert_eq!(config.delay_for_attempt(2), Duration::from_secs(2));
    assert_eq!(config.delay_for_attempt(3), Duration::from_secs(4));
    assert_eq!(config.delay_for_attempt(4), Duration::from_secs(8));
    assert_eq!(config.delay_for_attempt(5), Duration::from_secs(16));

    // Should be capped at max_backoff.
    assert_eq!(config.delay_for_attempt(6), Duration::from_secs(16));
    assert_eq!(config.delay_for_attempt(10), Duration::from_secs(16));
}

/// Test SshConfig defaults.
#[test]
fn test_ssh_config_defaults() {
    let config = SshConfig::default();

    assert_eq!(config.connect_timeout, Duration::from_secs(30));
    assert_eq!(config.command_timeout, Duration::from_secs(120));
    assert!(config.use_control_master);
    assert!(!config.disable_host_key_check);
}

/// Test SshConfig for_testing preset.
#[test]
fn test_ssh_config_for_testing() {
    let config = SshConfig::for_testing();

    assert!(config.disable_host_key_check);
    assert!(config.use_control_master);
    // Testing config should have shorter timeouts.
    assert!(config.connect_timeout < SshConfig::default().connect_timeout);
}

/// Test SshConfig for_production preset.
#[test]
fn test_ssh_config_for_production() {
    let config = SshConfig::for_production();

    assert!(!config.disable_host_key_check);
    assert!(config.use_control_master);
    assert!(config.retry.exponential_backoff);
}

/// Test SshConfig serde roundtrip.
#[test]
fn test_ssh_config_serde() {
    let config = SshConfig {
        connect_timeout: Duration::from_secs(15),
        command_timeout: Duration::from_secs(60),
        retry: RetryConfig::with_attempts(5).with_exponential_backoff(),
        use_control_master: false,
        control_master_persist: Duration::from_secs(120),
        disable_host_key_check: true,
    };

    let json = serde_json::to_string(&config).expect("serialize failed");
    let parsed: SshConfig = serde_json::from_str(&json).expect("deserialize failed");

    assert_eq!(config.connect_timeout, parsed.connect_timeout);
    assert_eq!(config.command_timeout, parsed.command_timeout);
    assert_eq!(config.use_control_master, parsed.use_control_master);
    assert_eq!(config.disable_host_key_check, parsed.disable_host_key_check);
}

/// Test complete RemoteHost JSON deserialization.
#[test]
fn test_remote_host_from_json() {
    let json = r#"{
        "host": "example.com",
        "port": 2222,
        "username": "admin",
        "os": "linux",
        "auth": {"type": "key-file", "path": "/path/to/key"},
        "tags": [{"key": "env", "value": "prod"}]
    }"#;

    let host: RemoteHost = serde_json::from_str(json).expect("deserialize failed");

    assert_eq!(host.host, "example.com");
    assert_eq!(host.port, 2222);
    assert_eq!(host.username, "admin");
    assert_eq!(host.os, OperatingSystem::Linux);
    assert!(matches!(host.auth, AuthMethod::KeyFile { .. }));
    assert_eq!(host.tags.len(), 1);
    assert!(host.has_tag("env", "prod"));
}

/// Test RemoteHost with default port from JSON.
#[test]
fn test_remote_host_default_port_json() {
    let json = r#"{
        "host": "example.com",
        "username": "admin",
        "os": "macos",
        "auth": {"type": "agent"}
    }"#;

    let host: RemoteHost = serde_json::from_str(json).expect("deserialize failed");

    assert_eq!(host.port, 22); // Default port
    assert_eq!(host.os, OperatingSystem::Macos);
}
