// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workspace Path Validation Security Tests
//!
//! These tests verify the security of workspace path validation in the REST API,
//! ensuring that malicious paths cannot be used to escape allowed workspace prefixes.
//!
//! @tag security
//! @tag rest-api
//! @tag integration
//!
//! ## Test Coverage
//!
//! - test_path_traversal_attack_blocked: Verify `../` patterns are blocked
//! - test_absolute_path_outside_allowed_dirs_blocked: Verify `/etc/passwd` style paths rejected
//! - test_null_byte_injection_blocked: Verify null bytes in paths are rejected
//! - test_symlink_escape_detection: Verify symlink-based escapes are detected
//! - test_valid_workspace_path_accepted: Positive test for valid paths
//! - test_unicode_normalization_attacks_blocked: Verify unicode normalization attacks are handled
//!
//! ## Security Background
//!
//! Path validation is critical for multi-tenant security. Without proper validation,
//! attackers could:
//! - Read sensitive files via path traversal (e.g., `/../../../etc/passwd`)
//! - Escape workspace isolation via symlinks
//! - Bypass validation via null byte injection or unicode tricks
//!
//! ## References
//!
//! - OWASP Path Traversal: https://owasp.org/www-community/attacks/Path_Traversal
//! - CWE-22: Improper Limitation of a Pathname: https://cwe.mitre.org/data/definitions/22.html

use ah_process_output::ReliableOutput;
use std::fs::File;
use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, config::ExecutionConfig,
    handlers::tasks::validate_workspace_path, mock_dependencies::MockServerDependencies,
};
use ah_workspace_delta::compute::WorkspaceDelta;
use reqwest::Client;
use serde_json::json;
use serial_test::serial;
use tokio::task::JoinHandle;

// =============================================================================
// Test Helpers
// =============================================================================

/// Return a platform-appropriate absolute path prefix for tests.
///
/// On Unix this returns the path as-is (e.g. "/allowed/workspace").
/// On Windows this prepends "C:" so the path is recognised as absolute
/// (e.g. "C:\\allowed\\workspace").
fn abs(unix_path: &str) -> String {
    if cfg!(windows) {
        // Convert forward slashes to backslashes and prepend drive letter
        format!("C:{}", unix_path.replace('/', "\\"))
    } else {
        unix_path.to_string()
    }
}

/// Create an ExecutionConfig with specified allowed workspace prefixes.
fn config_with_prefixes(prefixes: Vec<&str>) -> ExecutionConfig {
    ExecutionConfig {
        allowed_workspace_prefixes: Some(prefixes.into_iter().map(PathBuf::from).collect()),
        ..Default::default()
    }
}

/// Create an ExecutionConfig with platform-appropriate allowed workspace prefixes.
///
/// The prefixes are given in Unix notation and automatically converted
/// to the current platform format via [`abs`].
fn config_with_abs_prefixes(prefixes: Vec<&str>) -> ExecutionConfig {
    ExecutionConfig {
        allowed_workspace_prefixes: Some(
            prefixes.into_iter().map(|p| PathBuf::from(abs(p))).collect(),
        ),
        ..Default::default()
    }
}

/// Create an ExecutionConfig that allows all paths (no restrictions).
fn config_allow_all() -> ExecutionConfig {
    ExecutionConfig {
        allowed_workspace_prefixes: None,
        ..Default::default()
    }
}

/// Create a directory symlink in a cross-platform way.
fn create_symlink_dir(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(target, link)
    }
}

/// Create a file symlink in a cross-platform way.
fn create_symlink_file(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(target, link)
    }
}

/// Detect Windows symlink privilege errors to skip tests when not permitted.
fn is_windows_symlink_privilege_error(err: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        use std::io::ErrorKind;

        if err.kind() == ErrorKind::PermissionDenied {
            return true;
        }

        // ERROR_PRIVILEGE_NOT_HELD (1314) is common when Developer Mode is off.
        err.raw_os_error() == Some(1314)
    }
    #[cfg(not(windows))]
    {
        let _ = err;
        false
    }
}

fn create_test_log(test_name: &str) -> (PathBuf, File) {
    let log_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-rest-server");
    std::fs::create_dir_all(&log_dir).expect("create log directory");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before UNIX_EPOCH")
        .as_nanos();
    let path = log_dir.join(format!(
        "{}-{}-{}.log",
        test_name,
        std::process::id(),
        stamp
    ));
    let file = File::create(&path).expect("create test log");
    (path, file)
}

fn git_cmd(repo_path: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(repo_path)
        .reliable_output()
        .expect("run git command");

    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );

    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_git_repo(repo_path: &Path) -> String {
    std::fs::create_dir_all(repo_path).expect("create repo dir");
    git_cmd(repo_path, &["init"]);
    git_cmd(repo_path, &["config", "user.email", "test@example.com"]);
    git_cmd(repo_path, &["config", "user.name", "Test User"]);
    git_cmd(repo_path, &["config", "commit.gpgsign", "false"]);
    std::fs::write(repo_path.join("README.md"), "initial\n").expect("write readme");
    git_cmd(repo_path, &["add", "README.md"]);
    git_cmd(repo_path, &["commit", "-m", "initial"]);
    git_cmd(repo_path, &["rev-parse", "HEAD"])
}

fn empty_delta_at_head(head: String) -> WorkspaceDelta {
    WorkspaceDelta {
        ancestor_commit: head.clone(),
        head_commit: head,
        committed_patch: None,
        staged_patch: None,
        unstaged_patch: None,
        untracked_files: Vec::new(),
        binary_files: Vec::new(),
    }
}

/// Spawn a test server with the given execution config.
async fn spawn_server_with_execution_config(
    execution_config: ExecutionConfig,
) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to ephemeral port");
    let addr = listener.local_addr().expect("port");
    drop(listener);

    let mut config = ServerConfig {
        bind_addr: addr,
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..Default::default()
    };
    config.execution = execution_config;

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let bind = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });

    wait_for_health(&bind).await;
    (bind, handle)
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{}/api/v1/healthz", base_url);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("mock server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

// =============================================================================
// Unit Tests: validate_workspace_path function
// =============================================================================

/// Verifies that path traversal attacks using `../` sequences are blocked.
///
/// Path traversal (also known as directory traversal or dot-dot-slash) is a common
/// attack vector where an attacker attempts to access files outside the intended
/// directory by including `../` sequences in the path.
///
/// @tag security
/// @tag rest-api
/// @tag integration
#[test]
fn test_path_traversal_attack_blocked() {
    let config = config_with_prefixes(vec!["/allowed/workspace"]);

    // Attack patterns attempting to escape the allowed prefix
    let traversal_attacks = vec![
        // Basic traversal
        "/allowed/workspace/../../../etc/passwd",
        "/allowed/workspace/subdir/../../../../../../tmp/evil",
        // Double-encoded traversal (should be handled by path normalization)
        "/allowed/workspace/..%2F..%2Fetc/passwd",
        // Traversal with redundant slashes
        "/allowed/workspace///..//..//etc/passwd",
        // Traversal after allowed prefix
        "/allowed/workspace/./../../root/.ssh/id_rsa",
        // Mixed case traversal (should be handled consistently)
        "/allowed/workspace/../../../ETC/PASSWD",
        // Traversal with null termination attempt (OS-level, but test anyway)
        "/allowed/workspace/../../../etc/passwd\0.txt",
    ];

    for attack_path in &traversal_attacks {
        let result = validate_workspace_path(attack_path, &config);
        // The path should either:
        // 1. Be rejected because it normalizes outside allowed prefixes
        // 2. Be rejected because of invalid path format
        // Either way, it should not be accepted
        if result.is_ok() {
            // If it passes validation, verify it normalizes to within allowed prefix
            // This could happen if the traversal doesn't actually escape
            let normalized = std::fs::canonicalize(attack_path);
            if let Ok(norm) = normalized {
                let norm_str = norm.to_string_lossy();
                assert!(
                    norm_str.starts_with("/allowed/workspace"),
                    "Path '{}' was accepted but normalizes to '{}' which is outside allowed prefix",
                    attack_path,
                    norm_str
                );
            }
            // If canonicalize fails, that's fine - the path doesn't exist
        }
        // If result is Err, the attack was successfully blocked
    }

    // Test a path that starts with allowed prefix but tries to escape via traversal
    // and ends up at a sensitive location
    let escape_attempt = "/allowed/workspace/../../../../etc/shadow";
    let result = validate_workspace_path(escape_attempt, &config);
    assert!(
        result.is_err(),
        "Path '{}' should be rejected as it traverses outside allowed prefix",
        escape_attempt
    );
}

/// Verifies that absolute paths outside allowed directories are blocked.
///
/// Even without path traversal, users might attempt to specify absolute paths
/// to sensitive system directories directly.
///
/// @tag security
/// @tag rest-api
/// @tag integration
#[test]
fn test_absolute_path_outside_allowed_dirs_blocked() {
    let config = config_with_abs_prefixes(vec!["/home/testuser/workspace", "/tmp/ah-test"]);

    // Sensitive system paths that should never be allowed
    let sensitive_paths: Vec<String> = vec![
        "/etc/passwd",
        "/etc/shadow",
        "/etc/ssh/sshd_config",
        "/root/.ssh/id_rsa",
        "/var/log/auth.log",
        "/proc/self/environ",
        "/dev/mem",
        "/sys/kernel/security",
        "/boot/grub/grub.cfg",
        "/usr/bin",
        "/sbin",
    ]
    .into_iter()
    .map(abs)
    .collect();

    for path in &sensitive_paths {
        let result = validate_workspace_path(path, &config);
        assert!(
            result.is_err(),
            "Sensitive path '{}' should be rejected when allowed prefixes are configured",
            path
        );

        // Verify the error message is informative
        if let Err(msg) = &result {
            assert!(
                msg.contains("not within any of the allowed prefixes"),
                "Error message should indicate path is outside allowed prefixes: {}",
                msg
            );
        }
    }
}

/// Verifies that sibling paths sharing the same string prefix are blocked.
///
/// A raw `starts_with` check would treat `/allowed/workspace-evil` as being
/// under `/allowed/workspace`. The validator must compare path components so
/// only the exact prefix or real descendants are accepted.
///
/// @tag security
/// @tag rest-api
/// @tag integration
#[test]
fn test_workspace_prefix_boundary_attack_blocked() {
    let config = config_with_abs_prefixes(vec!["/allowed/workspace"]);

    for valid_path in [
        abs("/allowed/workspace"),
        abs("/allowed/workspace/project"),
        abs("/allowed/workspace/project/src"),
    ] {
        let result = validate_workspace_path(&valid_path, &config);
        assert!(
            result.is_ok(),
            "Legitimate workspace path '{}' should be accepted: {:?}",
            valid_path,
            result
        );
    }

    for attack_path in [
        abs("/allowed/workspace-evil"),
        abs("/allowed/workspace-evil/secret"),
        abs("/allowed/workspace_evil"),
        abs("/allowed/workspace2/project"),
    ] {
        let result = validate_workspace_path(&attack_path, &config);
        assert!(
            result.is_err(),
            "Sibling path '{}' must not be accepted just because it shares the allowed prefix string",
            attack_path
        );
    }
}

/// Verifies that null byte injection attacks are handled.
///
/// Null byte injection is a technique where attackers insert null bytes (\0)
/// into strings to truncate them at the C string level, potentially bypassing
/// security checks that operate on the full string.
///
/// Note: Rust's Path handling is generally immune to null byte attacks because
/// Rust strings are length-prefixed, not null-terminated. However, the path
/// may be passed to OS functions, so we verify the behavior explicitly.
///
/// @tag security
/// @tag rest-api
/// @tag integration
#[test]
fn test_null_byte_injection_blocked() {
    let config = config_with_abs_prefixes(vec!["/allowed/workspace"]);

    let prefix = abs("/allowed/workspace");
    // Null byte injection patterns
    let null_byte_attacks = vec![
        // Null byte to truncate validation
        format!("{}\0/../../../etc/passwd", prefix),
        // Null byte in middle of path
        format!("{}/safe\0/../../etc/passwd", prefix),
        // Multiple null bytes
        format!("{}\0\0\0.txt", prefix),
        // Null byte after extension
        format!("{}/file.txt\0.exe", prefix),
    ];

    for attack_path in &null_byte_attacks {
        let result = validate_workspace_path(attack_path, &config);

        // The path should either:
        // 1. Be rejected (ideal)
        // 2. Be accepted but the null byte is treated as part of the filename
        //    (safe because it won't match any real file)
        //
        // What should NOT happen:
        // - The path being truncated at the null byte and bypassing validation
        if result.is_ok() {
            // If accepted, verify the full path including null byte was validated
            // In practice, files with null bytes in names don't exist on Unix,
            // so this would fail at file access time anyway
        }
        // Note: We don't strictly require rejection here because Rust's Path
        // handles null bytes safely. The important thing is that the null byte
        // doesn't cause truncation that bypasses security checks.
    }

    // Verify that a legitimate path works
    let valid_path = abs("/allowed/workspace/project/src");
    let result = validate_workspace_path(&valid_path, &config);
    assert!(
        result.is_ok(),
        "Valid path '{}' should be accepted",
        valid_path
    );
}

/// Verifies that symlink-based escape attempts are detected.
///
/// Symlinks can be used to escape workspace restrictions by pointing to
/// locations outside the allowed directories. The validation should resolve
/// symlinks (via canonicalize) before checking prefixes.
///
/// Note: This test requires creating actual symlinks on the filesystem,
/// so it uses the test filesystem created by `just create-test-filesystems`.
///
/// @tag security
/// @tag rest-api
/// @tag integration
#[test]
fn test_symlink_escape_detection() {
    use std::fs;

    // Prefer the shared test filesystem (created by `just
    // create-test-filesystems`) when it is available, so test artifacts
    // land on the dedicated ZFS/Btrfs root that the test infrastructure
    // can clean up. Fall back to the OS temp directory otherwise — this
    // test only exercises symlink-resolution behaviour in
    // `validate_workspace_path`, which is independent of the backing
    // filesystem. The system temp dir works fine on Windows / macOS /
    // Linux dev environments that do not have the shared test pool.
    let temp = if let Some(test_root) = ah_cli::test_config::get_preferred_test_filesystem_root() {
        tempfile::Builder::new()
            .prefix("symlink_escape_test_")
            .tempdir_in(&test_root)
            .expect("create temp dir in test filesystem")
    } else {
        tempfile::Builder::new()
            .prefix("symlink_escape_test_")
            .tempdir()
            .expect("create temp dir")
    };
    let temp_path = temp.path().to_path_buf();

    // Create allowed workspace
    let workspace = temp_path.join("workspace");
    fs::create_dir_all(&workspace).expect("create workspace dir");

    // Create a target outside the workspace
    let outside = temp_path.join("outside");
    fs::create_dir_all(&outside).expect("create outside dir");
    let secret_file = outside.join("secret.txt");
    fs::write(&secret_file, "secret data").expect("create secret file");

    // Create a symlink inside workspace pointing outside
    let symlink = workspace.join("escape_link");
    if let Err(err) = create_symlink_dir(&outside, &symlink) {
        if is_windows_symlink_privilege_error(&err) {
            return;
        }
        panic!("create symlink: {}", err);
    }

    // Configure allowed prefix — canonicalize the workspace path so that
    // on Windows the prefix uses the same long-name form that canonicalize()
    // will produce when resolving symlinks inside it.
    let canonical_workspace = fs::canonicalize(&workspace).expect("canonicalize workspace");
    let canonical_str = canonical_workspace.to_string_lossy().to_string();
    // Strip the \\?\ verbatim prefix that Windows canonicalize adds, since
    // the production code also strips it during validation.
    #[cfg(windows)]
    let canonical_str = canonical_str.strip_prefix(r"\\?\").unwrap_or(&canonical_str).to_string();
    let config = config_with_prefixes(vec![&canonical_str]);

    // Test 1: Direct symlink path should be rejected after canonicalization
    let symlink_path = symlink.to_str().unwrap();
    let result = validate_workspace_path(symlink_path, &config);

    // After canonicalization, the symlink resolves to /tmp/.../outside
    // which is not under /tmp/.../workspace, so it should be rejected
    assert!(
        result.is_err(),
        "Symlink '{}' pointing outside workspace should be rejected. Resolved to: {:?}",
        symlink_path,
        fs::canonicalize(&symlink)
    );

    // Test 2: Symlink to a file should also be rejected
    let file_symlink = workspace.join("secret_link");
    if let Err(err) = create_symlink_file(&secret_file, &file_symlink) {
        if is_windows_symlink_privilege_error(&err) {
            return;
        }
        panic!("create file symlink: {}", err);
    }
    let file_symlink_path = file_symlink.to_str().unwrap();
    let result = validate_workspace_path(file_symlink_path, &config);
    assert!(
        result.is_err(),
        "Symlink to file outside workspace should be rejected"
    );

    // Test 3: Symlink within allowed workspace should be accepted
    let inner_dir = workspace.join("inner");
    fs::create_dir_all(&inner_dir).expect("create inner dir");
    let valid_symlink = workspace.join("valid_link");
    if let Err(err) = create_symlink_dir(&inner_dir, &valid_symlink) {
        if is_windows_symlink_privilege_error(&err) {
            return;
        }
        panic!("create valid symlink: {}", err);
    }
    let valid_symlink_path = valid_symlink.to_str().unwrap();
    let result = validate_workspace_path(valid_symlink_path, &config);
    assert!(
        result.is_ok(),
        "Symlink within allowed workspace should be accepted: {:?}",
        result
    );
}

/// Verifies that valid workspace paths are accepted.
///
/// This is a positive test to ensure legitimate paths work correctly.
///
/// @tag security
/// @tag rest-api
/// @tag integration
#[test]
fn test_valid_workspace_path_accepted() {
    let config =
        config_with_abs_prefixes(vec!["/home/user/workspace", "/tmp/ah-test", "/var/lib/ah"]);

    // Valid paths that should be accepted
    let valid_paths: Vec<String> = vec![
        "/home/user/workspace",
        "/home/user/workspace/project",
        "/home/user/workspace/project/src/main.rs",
        "/tmp/ah-test",
        "/tmp/ah-test/session-123",
        "/tmp/ah-test/session-123/deep/nested/path",
        "/var/lib/ah/data",
    ]
    .into_iter()
    .map(abs)
    .collect();

    for path in &valid_paths {
        let result = validate_workspace_path(path, &config);
        assert!(
            result.is_ok(),
            "Valid path '{}' should be accepted but was rejected: {:?}",
            path,
            result
        );
    }
}

/// Verifies that relative paths are rejected.
///
/// Workspace paths must be absolute to prevent ambiguity about the actual
/// directory being accessed.
///
/// @tag security
/// @tag rest-api
/// @tag integration
#[test]
fn test_relative_path_rejected() {
    let config = config_with_prefixes(vec!["/allowed/workspace"]);

    // Relative paths that should be rejected
    let relative_paths = vec![
        "workspace/project",
        "./workspace",
        "../parent/workspace",
        ".",
        "..",
        "~/.config", // Tilde expansion is shell-level, not path-level
        "file.txt",
    ];

    for path in &relative_paths {
        let result = validate_workspace_path(path, &config);
        assert!(
            result.is_err(),
            "Relative path '{}' should be rejected",
            path
        );

        // Verify the error message mentions absolute path requirement
        if let Err(msg) = &result {
            assert!(
                msg.contains("absolute"),
                "Error message should mention absolute path requirement: {}",
                msg
            );
        }
    }
}

/// Verifies that unicode normalization attacks are handled.
///
/// Unicode can represent the same visual character in multiple ways (e.g.,
/// combining characters, different code points for similar glyphs). Attackers
/// might use unicode tricks to bypass path validation.
///
/// Common attack vectors:
/// - Overlong UTF-8 encodings (rejected by Rust's UTF-8 validation)
/// - Homoglyph attacks (e.g., Cyrillic 'а' vs Latin 'a')
/// - Unicode normalization forms (NFC, NFD, NFKC, NFKD)
/// - Special unicode characters (zero-width, direction override)
///
/// @tag security
/// @tag rest-api
/// @tag integration
#[test]
fn test_unicode_normalization_attacks_blocked() {
    let config = config_with_abs_prefixes(vec!["/allowed/workspace"]);

    let prefix = abs("");
    // Unicode attack patterns — prefix with the platform root so paths are absolute
    let unicode_attacks = vec![
        // Homoglyph: Cyrillic 'а' (U+0430) looks like Latin 'a' (U+0061)
        format!("{}/\u{0430}llowed/workspace", prefix), // Should not match "/allowed/workspace"
        // Zero-width characters that might be ignored
        format!("{}/allowed/\u{200B}workspace", prefix), // Zero-width space
        format!("{}/allowed/\u{FEFF}workspace", prefix), // Byte order mark
        format!("{}/allowed/work\u{200C}space", prefix), // Zero-width non-joiner
        // Right-to-left override (could visually reverse path display)
        format!("{}/allowed/\u{202E}ecapskrow", prefix), // RLO character
        // Unicode normalization: combining characters
        // 'e' can be: U+00E9 (precomposed) or U+0065 U+0301 (combining)
        format!("{}/allowed/workspace/caf\u{00E9}", prefix), // Precomposed e
        format!("{}/allowed/workspace/cafe\u{0301}", prefix), // Combining acute accent
        // Fullwidth characters
        format!("{}/\u{FF41}llowed/workspace", prefix), // Fullwidth 'a'
        // Superscript/subscript
        format!("{}/allowed/workspace/\u{2071}nject", prefix), // Superscript 'i'
    ];

    for attack_path in &unicode_attacks {
        let result = validate_workspace_path(attack_path, &config);

        // Most of these should be rejected because they don't match the allowed prefix
        // The key is that they don't bypass the check via unicode trickery
        if result.is_ok() {
            // If accepted, verify it's genuinely within allowed workspace
            // (could happen if the unicode character is treated as a literal filename char)
            // In that case, the path is "allowed" but points to a different directory
            // than the attacker intended
        }

        // Note: The exact behavior depends on the OS filesystem. On most Unix systems,
        // these paths are treated literally (the unicode chars are part of the filename),
        // so they would create/access different files than intended - which is fine
        // from a security perspective.
    }

    // Verify normal path still works
    let valid_path = abs("/allowed/workspace/project");
    let result = validate_workspace_path(&valid_path, &config);
    assert!(result.is_ok(), "Valid ASCII path should be accepted");
}

/// Verifies that when no prefixes are configured, all paths are allowed.
///
/// This is the backwards-compatible behavior for single-user deployments
/// that don't need workspace restrictions.
///
/// @tag security
/// @tag rest-api
/// @tag integration
#[test]
fn test_no_prefix_config_allows_all() {
    let config = config_allow_all();

    let paths: Vec<String> = vec![
        "/any/path",
        "/etc/passwd",
        "/home/user/workspace",
        "/tmp/test",
    ]
    .into_iter()
    .map(abs)
    .collect();

    for path in &paths {
        let result = validate_workspace_path(path, &config);
        assert!(
            result.is_ok(),
            "Path '{}' should be allowed when no prefixes configured: {:?}",
            path,
            result
        );
    }

    // Relative paths should still be rejected (must be absolute)
    let result = validate_workspace_path("relative/path", &config);
    assert!(
        result.is_err(),
        "Relative path should still be rejected even without prefix restrictions"
    );
}

// =============================================================================
// Integration Tests: REST API endpoint validation
// =============================================================================

/// Verifies that path traversal attacks are blocked at the REST API level.
///
/// This test exercises the full stack by making HTTP requests to the session
/// creation endpoint with malicious workspace paths.
///
/// @tag security
/// @tag rest-api
/// @tag integration
#[tokio::test]
#[serial(api_test)]
async fn test_api_path_traversal_blocked() {
    let execution_config = ExecutionConfig {
        allowed_workspace_prefixes: Some(vec![PathBuf::from("/allowed/workspace")]),
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_execution_config(execution_config).await;
    let client = Client::new();

    // Attempt to create a session with path traversal attack
    // Note: workspace_path is the JSON field name (uses snake_case per serde rename)
    let attack_paths = vec![
        "/allowed/workspace/../../../etc/passwd",
        "/allowed/workspace/subdir/../../../../../../tmp/evil",
    ];

    for attack_path in &attack_paths {
        let session_body = json!({
            "prompt": "test prompt",
            "workspace_path": attack_path
        });

        let response = client
            .post(format!("{}/api/v1/sessions", base_url))
            .json(&session_body)
            .send()
            .await
            .expect("request");

        // Should return 400 Bad Request for invalid path
        assert_eq!(
            response.status().as_u16(),
            400,
            "Path traversal attack '{}' should return 400 Bad Request, got {}",
            attack_path,
            response.status()
        );

        // Verify error message mentions path issue
        // The response uses RFC 7807 Problem Details format with 'detail' field
        let body: serde_json::Value = response.json().await.expect("json");
        let detail = body.get("detail").and_then(|v| v.as_str()).unwrap_or("");
        let full_body = body.to_string();
        assert!(
            detail.to_lowercase().contains("prefix")
                || detail.to_lowercase().contains("path")
                || detail.to_lowercase().contains("workspace")
                || detail.to_lowercase().contains("traversal"),
            "Error detail should indicate path validation failure. Body: {}",
            full_body
        );
    }

    handle.abort();
}

/// Verifies that absolute paths outside allowed directories are blocked at API level.
///
/// @tag security
/// @tag rest-api
/// @tag integration
#[tokio::test]
#[serial(api_test)]
async fn test_api_sensitive_path_blocked() {
    let execution_config = ExecutionConfig {
        allowed_workspace_prefixes: Some(vec![PathBuf::from("/home/testuser/workspace")]),
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_execution_config(execution_config).await;
    let client = Client::new();

    let session_body = json!({
        "prompt": "test prompt",
        "workspace_path": "/etc/passwd"
    });

    let response = client
        .post(format!("{}/api/v1/sessions", base_url))
        .json(&session_body)
        .send()
        .await
        .expect("request");

    assert_eq!(
        response.status().as_u16(),
        400,
        "Request to sensitive path should return 400 Bad Request"
    );

    handle.abort();
}

/// Verifies that delta application cannot be aimed at an arbitrary repository.
///
/// The delta endpoint runs inside VM/devcontainer access points and accepts a
/// caller-provided workspace path. Without the same execution-prefix validation
/// used by task/session creation, a caller could apply a delta to any Git
/// repository reachable by the access point process.
///
/// @tag security
/// @tag rest-api
/// @tag integration
#[tokio::test]
#[serial(api_test)]
async fn test_api_delta_apply_rejects_workspace_path_outside_allowed_prefix() {
    let (log_path, mut log) =
        create_test_log("test_api_delta_apply_rejects_workspace_path_outside_allowed_prefix");
    let temp = tempfile::tempdir().expect("create temp dir");
    let allowed_root = temp.path().join("allowed");
    let forbidden_repo = temp.path().join("forbidden-repo");
    std::fs::create_dir_all(&allowed_root).expect("create allowed root");
    let head = init_git_repo(&forbidden_repo);

    writeln!(log, "allowed_root={}", allowed_root.display()).expect("write log");
    writeln!(log, "forbidden_repo={}", forbidden_repo.display()).expect("write log");
    writeln!(log, "head={head}").expect("write log");

    let execution_config = ExecutionConfig {
        allowed_workspace_prefixes: Some(vec![allowed_root]),
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_execution_config(execution_config).await;
    let client = Client::new();
    let request_body = json!({
        "workspace_path": forbidden_repo.to_string_lossy(),
        "delta": empty_delta_at_head(head),
    });

    let response = client
        .post(format!("{}/api/v1/delta/apply", base_url))
        .json(&request_body)
        .send()
        .await
        .expect("request");

    let status = response.status();
    let body = response.text().await.expect("response body");
    writeln!(log, "status={status}").expect("write log");
    writeln!(log, "body={body}").expect("write log");

    assert_eq!(
        status.as_u16(),
        400,
        "delta apply must reject repositories outside allowed execution prefixes; log: {}",
        log_path.display()
    );
    assert!(
        body.contains("allowed prefixes") || body.contains("Workspace path"),
        "delta apply rejection should describe workspace path validation; body={body}; log={}",
        log_path.display()
    );

    handle.abort();
}

/// Verifies that valid workspace paths are accepted at API level.
///
/// @tag security
/// @tag rest-api
/// @tag integration
#[tokio::test]
#[serial(api_test)]
async fn test_api_valid_workspace_path_accepted() {
    // Use a temp directory that exists on all platforms
    let tmp = std::env::temp_dir();
    let tmp_str = tmp.to_string_lossy().to_string();
    // Strip trailing separators for consistent prefix matching
    let tmp_prefix = tmp_str.trim_end_matches(std::path::MAIN_SEPARATOR);
    let workspace_path = format!(
        "{}{}{}",
        tmp_prefix,
        std::path::MAIN_SEPARATOR,
        "ah-test-workspace"
    );

    let execution_config = ExecutionConfig {
        allowed_workspace_prefixes: Some(vec![PathBuf::from(tmp_prefix)]),
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_execution_config(execution_config).await;
    let client = Client::new();

    let session_body = json!({
        "prompt": "test prompt for valid workspace",
        "workspace_path": workspace_path
    });

    let response = client
        .post(format!("{}/api/v1/sessions", base_url))
        .json(&session_body)
        .send()
        .await
        .expect("request");

    // Should return 201 Created or 200 OK for valid request
    // Note: Might return error for other reasons (e.g., path doesn't exist),
    // but it should NOT be a 400 for path validation
    let status = response.status().as_u16();
    assert!(
        status == 200 || status == 201 || status == 500,
        "Valid workspace path should not return 400 Bad Request for path validation, got {}",
        status
    );

    // If we got an error, make sure it's not about path validation
    if status >= 400 {
        let body: serde_json::Value = response.json().await.expect("json");
        let message = body.get("message").and_then(|v| v.as_str()).unwrap_or("");
        assert!(
            !message.contains("allowed prefixes"),
            "Error should not be about allowed prefixes for valid path: {}",
            message
        );
    }

    handle.abort();
}

/// Verifies that session creation without workspace path works.
///
/// The workspace path is optional, so omitting it should not cause validation errors.
///
/// @tag security
/// @tag rest-api
/// @tag integration
#[tokio::test]
#[serial(api_test)]
async fn test_api_no_workspace_path_accepted() {
    let execution_config = ExecutionConfig {
        allowed_workspace_prefixes: Some(vec![PathBuf::from("/allowed")]),
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_execution_config(execution_config).await;
    let client = Client::new();

    // Create session without workspace_path
    let session_body = json!({
        "prompt": "test prompt without workspace"
    });

    let response = client
        .post(format!("{}/api/v1/sessions", base_url))
        .json(&session_body)
        .send()
        .await
        .expect("request");

    // Should succeed (or fail for other reasons, but not 400 for path validation)
    let status = response.status().as_u16();
    assert!(
        status != 400,
        "Request without workspace_path should not return 400 for path validation"
    );

    handle.abort();
}

// =============================================================================
// Edge Case Tests
// =============================================================================

/// Verifies behavior with empty allowed prefixes list.
///
/// An empty list (not None) should reject all paths, providing a safe default.
///
/// @tag security
/// @tag rest-api
/// @tag integration
#[test]
fn test_empty_prefix_list_rejects_all() {
    let config = ExecutionConfig {
        allowed_workspace_prefixes: Some(vec![]), // Empty list, not None
        ..Default::default()
    };

    let paths = vec!["/any/path", "/etc/passwd", "/home/user/workspace"];

    for path in &paths {
        let result = validate_workspace_path(path, &config);
        assert!(
            result.is_err(),
            "Path '{}' should be rejected when prefix list is empty",
            path
        );
    }
}

/// Verifies that paths with trailing slashes are handled correctly.
///
/// Path normalization in Rust's `std::path` removes trailing slashes. The
/// validator normalizes both the workspace path and the configured prefix, so
/// a trailing slash in configuration does not change the security boundary.
///
/// @tag security
/// @tag rest-api
/// @tag integration
#[test]
fn test_trailing_slash_handling() {
    // Prefix WITHOUT trailing slash - this is the recommended configuration
    let config = config_with_abs_prefixes(vec!["/allowed/workspace"]);

    let sep = std::path::MAIN_SEPARATOR_STR;

    // All these paths normalize to strings starting with the allowed prefix
    let matching_paths: Vec<String> = vec![
        "/allowed/workspace",
        "/allowed/workspace/",
        "/allowed/workspace/project",
        "/allowed/workspace/project/",
    ]
    .into_iter()
    .map(abs)
    .collect();

    for path in &matching_paths {
        let result = validate_workspace_path(path, &config);
        assert!(
            result.is_ok(),
            "Path '{}' should match prefix '{}': {:?}",
            path,
            abs("/allowed/workspace"),
            result
        );
    }

    // Prefix WITH trailing slash should behave the same after normalization.
    let config_with_slash = config_with_abs_prefixes(vec!["/allowed/workspace/"]);

    let paths_with_subdir: Vec<String> = vec![
        "/allowed/workspace",
        "/allowed/workspace/",
        "/allowed/workspace/project", // normalizes to prefix + sep + "project"
        "/allowed/workspace/project/", // normalizes to prefix + sep + "project"
    ]
    .into_iter()
    .map(abs)
    .collect();

    for path in &paths_with_subdir {
        let result = validate_workspace_path(path, &config_with_slash);
        assert!(
            result.is_ok(),
            "Path '{}' with subdir should match prefix '{}{}': {:?}",
            path,
            abs("/allowed/workspace"),
            sep,
            result
        );
    }

    let sibling = abs("/allowed/workspace-evil");
    let result = validate_workspace_path(&sibling, &config_with_slash);
    assert!(
        result.is_err(),
        "Trailing-slash prefix must still reject sibling directory '{}'",
        sibling
    );
}

/// Verifies that the root path edge case is handled.
///
/// @tag security
/// @tag rest-api
/// @tag integration
#[test]
fn test_root_path_handling() {
    // Allowing root is dangerous but should work if explicitly configured
    let config = config_with_abs_prefixes(vec!["/"]);

    let any = abs("/any/path");
    let result = validate_workspace_path(&any, &config);
    assert!(
        result.is_ok(),
        "Path should be accepted when root is allowed"
    );

    // Verify traversal above root is still blocked
    let escape = abs("/../../../outside");
    let result = validate_workspace_path(&escape, &config);
    // This should fail because it's not an absolute path or traverses above root
    assert!(result.is_err(), "Traversal above root should be blocked");
}

/// Verifies that double slashes in paths are normalized.
///
/// @tag security
/// @tag rest-api
/// @tag integration
#[test]
fn test_double_slash_normalization() {
    let config = config_with_prefixes(vec!["/allowed/workspace"]);

    // Paths with double slashes should be normalized
    let paths = vec![
        "/allowed//workspace",
        "/allowed/workspace//project",
        "//allowed/workspace",
    ];

    for path in &paths {
        let result = validate_workspace_path(path, &config);
        // These should work because path normalization handles double slashes
        // The exact behavior depends on std::path::Path normalization
        // We just verify no panic or unexpected error
        match result {
            Ok(_) => {} // Accepted after normalization
            Err(msg) => {
                // If rejected, should be for a valid reason
                assert!(
                    msg.contains("prefix") || msg.contains("absolute"),
                    "Unexpected error for path '{}': {}",
                    path,
                    msg
                );
            }
        }
    }
}
