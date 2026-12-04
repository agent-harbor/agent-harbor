# How to Skip Tests in CI

This guide explains how to properly skip tests that cannot run in the CI environment while
maintaining visibility into which tests are being skipped and why.

## Overview

Some tests require resources that are not available in CI (e.g., FUSE filesystems, specific
hardware, GUI access). Rather than silently skipping these tests or using `#[ignore]`, we use
the `ci-skip-tracker` crate to:

1. Check if running on a CI runner (via the `GITHUB_ACTIONS` environment variable; `CI` does
   not count, because a package setup hook exports `CI=1` into every dev shell, see
   [Cargo-Target-Disk-Policy.md](Cargo-Target-Disk-Policy.md) § 6)
2. Record skipped tests with reasons to a tracking directory
3. Post a summary of skipped tests as a PR comment

This approach ensures transparency about which tests are not running in CI and why.

## Quick Start

Add the `ci-skip-tracker` dependency to your crate's `Cargo.toml`:

```toml
[dev-dependencies]
ci-skip-tracker = { workspace = true }
```

Then use the `skip_in_ci!` macro at the beginning of your test:

```rust
use ci_skip_tracker::skip_in_ci;

#[test]
fn test_that_requires_fuse() {
    skip_in_ci!("FUSE filesystem not available in CI");

    // Test code that only runs locally...
    mount_fuse_filesystem();
    // ...
}
```

## Available Macros

### `skip_in_ci!`

For standard synchronous tests:

```rust
use ci_skip_tracker::skip_in_ci;

#[test]
fn test_sync() {
    skip_in_ci!("Reason for skipping");
    // Test body...
}
```

### `skip_in_ci_async!`

For async tests (e.g., with `#[tokio::test]`):

```rust
use ci_skip_tracker::skip_in_ci_async;

#[tokio::test]
async fn test_async() {
    skip_in_ci_async!("Reason for skipping");
    // Async test body...
}
```

### `skip_in_ci_result!`

For tests that return a `Result`:

```rust
use ci_skip_tracker::skip_in_ci_result;

#[test]
fn test_with_result() -> Result<(), Box<dyn std::error::Error>> {
    skip_in_ci_result!("Reason for skipping");
    // Test body that returns Result...
    Ok(())
}
```

## Writing Good Skip Reasons

The skip reason should be:

- **Concise**: One line, typically 5-15 words
- **Specific**: Explain what resource or capability is missing
- **Actionable**: Help future readers understand when/how the test could be enabled

### Good Examples

```rust
skip_in_ci!("FUSE filesystem not available in CI runners");
skip_in_ci!("Requires macOS sandbox entitlements");
skip_in_ci!("GUI test - needs X11/Wayland display");
skip_in_ci!("Requires KVM for VM-based testing");
skip_in_ci!("Network test needs real external connectivity");
```

### Avoid

```rust
skip_in_ci!("Skip in CI");           // Not informative
skip_in_ci!("Doesn't work");         // Not actionable
skip_in_ci!("TODO: fix this test");  // Use #[ignore] for broken tests instead
```

## How It Works

### Recording Skipped Tests

When a test is skipped in CI:

1. The macro checks if the `GITHUB_ACTIONS` environment variable is set
2. If yes, it logs a warning via `tracing`
3. Records the test name and reason to `.ci-skipped-tests/<PID>.txt`
4. Returns early from the test function

Each test process writes to its own file (named by PID) to avoid write contention in parallel
test execution.

### CI Workflow Integration

The CI workflow:

1. **Cleans** the `.ci-skipped-tests/` directory before tests start
2. **Runs** tests with `just test-rust-shard`
3. **Uploads** the skipped tests directory as an artifact
4. **Collects** artifacts from all test shards
5. **Posts** a summary comment on the PR

### PR Comment Format

The posted comment includes:

- Total count of skipped tests
- A table showing each test name and skip reason
- Link to this documentation

Example:

> ### Tests Skipped in CI
>
> **5 test(s)** were skipped in this CI run.
>
> | Test Name            | Reason                              |
> | -------------------- | ----------------------------------- |
> | `test_fuse_mount`    | FUSE filesystem not available in CI |
> | `test_macos_sandbox` | Requires macOS sandbox entitlements |

## Migrating from Manual CI Checks

If you have tests using the old pattern:

```rust
// OLD PATTERN - don't use this anymore
if std::env::var("CI").is_ok() {
    warn!("Skipping test in CI environment");
    return;
}
```

Replace with:

```rust
// NEW PATTERN
use ci_skip_tracker::skip_in_ci;

skip_in_ci!("Describe why this test cannot run in CI");
```

## When to Use `skip_in_ci!` vs `#[ignore]`

| Situation                                                | Use                                     |
| -------------------------------------------------------- | --------------------------------------- |
| Test requires CI-unavailable resources (FUSE, GUI, etc.) | `skip_in_ci!`                           |
| Test is temporarily broken and needs fixing              | `#[ignore]`                             |
| Test is slow but works in CI                             | `#[ignore]` or run in a separate CI job |
| Test is platform-specific                                | Combine with `#[cfg(...)]`              |

## Platform-Specific Skipping

For tests that should only run on certain platforms AND skip in CI:

```rust
#[test]
#[cfg(target_os = "macos")]
fn test_macos_only() {
    skip_in_ci!("macFUSE not installed on CI runners");
    // Test code...
}
```

## Local Development

When running tests locally, in the dev shell or outside it, the `skip_in_ci!` macros do nothing and tests
run normally. This ensures you get full test coverage during local development.

To test the CI-skip behavior locally:

```bash
GITHUB_ACTIONS=true just test-rust-single test_name
```

## Directory Structure

```
.ci-skipped-tests/
├── 12345.txt    # Records from process with PID 12345
├── 12346.txt    # Records from process with PID 12346
└── ...          # Each test process gets its own file
```

Each file contains lines in the format:

```
test_name | Skip reason
another_test | Another reason
```

## Troubleshooting

### Tests Not Being Recorded

1. Ensure `ci-skip-tracker` is in `dev-dependencies`
2. Check that `CI_SKIP_TRACKER_WORKSPACE_ROOT` is set (done automatically by `just` targets)
3. Verify the `.ci-skipped-tests/` directory is writable

### Missing PR Comment

1. Ensure the PR has `pull-requests: write` permission for the CI workflow
2. Check if any tests were actually skipped
3. Look for the `report-skipped-tests` job in the CI run

### Duplicate Entries

The report automatically deduplicates entries. If you see duplicates, it may be because
the same test ran in multiple shards (which shouldn't normally happen with proper sharding).

## API Reference

See the `ci-skip-tracker` crate documentation for the full API:

```rust
// Check if running in CI
ci_skip_tracker::is_ci() -> bool

// Record a skipped test manually
ci_skip_tracker::record_skipped_test(test_name: &str, reason: &str)

// Get the current test name from thread name
ci_skip_tracker::current_test_name() -> String

// Get path to skipped tests directory
ci_skip_tracker::skipped_tests_dir() -> PathBuf

// Clean up the skipped tests directory
ci_skip_tracker::cleanup_skipped_tests_dir() -> std::io::Result<()>
```
