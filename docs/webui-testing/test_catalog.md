# Test Catalog Author Guide

This guide explains how to write well-documented tests that integrate with the `cargo-test-catalog` tool. The test catalog enables structured test discovery, filtering, and reporting across the workspace.

## Overview

The test catalog extracts metadata from Rust test functions by parsing their documentation comments. This metadata includes:

- **Summary**: A brief description of what the test verifies
- **Tags**: Classification labels for filtering and organization
- **Spec**: Reference to specification files and requirements

By adding documentation to your tests, you enable:

1. **Discovery**: Find tests by tags or other criteria
2. **Reporting**: Generate test catalogs for CI/CD dashboards
3. **Linting**: Catch missing documentation and metadata issues early
4. **Organization**: Group related tests for selective execution
5. **Traceability**: Link tests to specification requirements

## Writing Test Documentation

### Required: Summary Line

Every test **must** have a doc comment with a summary line. The summary is the first non-empty, non-directive line of the documentation comment.

**Good example:**

```rust
/// Verifies that user authentication succeeds with valid credentials.
#[test]
fn test_auth_valid_credentials() {
    // ...
}
```

**Bad example (missing summary):**

```rust
/// @tag auth
#[test]
fn test_auth_valid_credentials() {
    // Missing summary line - lint rule R002 will fire
}
```

**Tips for writing good summaries:**

- Start with an action verb (Verifies, Tests, Checks, Ensures)
- Be specific about what the test validates
- Keep it concise (one line, under 80 characters if possible)
- Avoid redundant phrases like "This test tests..."

### Detailed Descriptions for Complex Tests

For non-trivial tests, add a detailed description after the summary line. This description should explain:

- **What** the test verifies in more detail
- **Why** this behavior matters (edge cases, security implications, etc.)
- **How** the test validates the behavior (key assertions, setup conditions)
- **References** to specification requirements being verified

Reference specs directly in the description to keep things DRY - don't duplicate specification text when a reference suffices.

**Example with detailed description:**

```rust
/// Verifies branch binding prevents concurrent modifications.
///
/// This test validates the mutual exclusion guarantees specified in
/// specs/AgentHarborFS/Control-Plane.md#R4.1 (Branch Binding Semantics).
///
/// The test:
/// 1. Creates a snapshot and branch
/// 2. Binds the branch to process A
/// 3. Attempts to bind the same branch to process B
/// 4. Verifies the second bind fails with ConflictError
///
/// This prevents data corruption from concurrent writes to the same
/// branch, which is critical for AgentHarborFS integrity.
///
/// @tag agentharborfs
/// @tag integration
/// @spec specs/AgentHarborFS/Control-Plane.md#R4.1
#[test]
fn test_branch_binding_mutual_exclusion() {
    // ...
}
```

**When to add detailed descriptions:**

- Tests for complex business logic or multi-step workflows
- Tests that verify security-critical behavior
- Tests for edge cases that aren't obvious from the function name
- Tests that implement specific specification requirements
- Tests with non-trivial setup or assertions

Simple unit tests (e.g., `test_add_returns_sum`) typically don't need detailed descriptions - the summary line is sufficient.

### Tags (`@tag`)

Tags classify tests for filtering and organization. Use the `@tag` directive to add one or more tags to a test.

#### Format Requirements

Tag slugs must follow this pattern: `^[a-z0-9][a-z0-9_-]{0,31}$`

This means:

- **Start** with a lowercase letter (`a-z`) or digit (`0-9`)
- **Contain** only lowercase letters, digits, underscores (`_`), or hyphens (`-`)
- **Maximum length**: 32 characters

#### Syntax

```rust
/// Test summary here.
/// @tag slug-name
/// @tag another_tag
#[test]
fn test_example() { }
```

Values can optionally be wrapped in angle brackets:

```rust
/// @tag <auth>
/// @tag <smoke-test>
```

#### Valid Tag Examples

| Tag            | Description                     |
| -------------- | ------------------------------- |
| `smoke`        | Smoke tests that run quickly    |
| `regression`   | Regression test suite           |
| `integration`  | Integration tests               |
| `unit`         | Unit tests                      |
| `slow`         | Tests that take a long time     |
| `db`           | Tests requiring database access |
| `auth`         | Authentication-related tests    |
| `api`          | API endpoint tests              |
| `1-basic`      | Tags can start with digits      |
| `feature_flag` | Underscores are allowed         |

#### Invalid Tag Examples

| Tag                                      | Problem                        |
| ---------------------------------------- | ------------------------------ |
| `Smoke`                                  | Uppercase letters not allowed  |
| `smoke test`                             | Spaces not allowed             |
| `-invalid`                               | Cannot start with hyphen       |
| `_invalid`                               | Cannot start with underscore   |
| `test@auth`                              | Special characters not allowed |
| `this-tag-is-way-too-long-for-the-limit` | Exceeds 32 characters          |

#### Tag Naming Conventions

Follow these conventions for consistent tag usage across the codebase:

1. **Use kebab-case**: Prefer `smoke-test` over `smoke_test` or `smokeTest`
2. **Be specific**: Use `db-postgres` instead of just `db` when relevant
3. **Use common categories**:
   - Scope: `unit`, `integration`, `e2e`
   - Speed: `fast`, `slow`
   - Features: `auth`, `api`, `db`, `fs`
   - Priority: `smoke`, `regression`, `critical`

### Spec References (`@spec`)

Link tests to specification files and requirements using the `@spec` directive. This provides traceability between tests and the requirements they verify.

```rust
/// Verifies branch creation follows the AgentHarborFS specification.
/// @tag agentharborfs
/// @spec specs/AgentHarborFS/Control-Plane.md#R3.2
#[test]
fn test_branch_creation() { }
```

```rust
/// Validates session metadata persistence per M15 requirements.
/// @tag session
/// @spec specs/Session-Management.status.org#M15
#[test]
fn test_session_persistence() { }
```

The spec reference format is flexible but recommended patterns include:

- `specs/Path/To/Spec.md#RequirementId`
- `specs/Path/To/Spec.status.org#MilestoneNumber`
- `Spec-Name#Section.Number`

If multiple `@spec` directives appear, the **last one wins**.

## Complete Example

Here is a fully documented test function:

```rust
/// Verifies that user login succeeds with valid credentials.
///
/// This test checks the complete authentication flow including:
/// - Credential validation
/// - Session token generation
/// - User profile loading
///
/// @tag auth
/// @tag smoke
/// @tag integration
/// @spec specs/Auth/Login-Flow.md#R2.1
#[test]
fn test_user_login_success() {
    let credentials = Credentials::new("user@example.com", "password123");
    let result = auth_service.login(&credentials);

    assert!(result.is_ok());
    assert!(result.unwrap().token.is_some());
}
```

The catalog extracts:

- **Summary**: "Verifies that user login succeeds with valid credentials."
- **Details**: The full markdown documentation (with directive lines removed)
- **Tags**: `["auth", "smoke", "integration"]`
- **Spec**: `"specs/Auth/Login-Flow.md#R2.1"`

## Running the Tools

### List Tests

Display all tests in the catalog with optional filtering:

```bash
# List all tests
cargo test-catalog list

# List in JSON format
cargo test-catalog list --format json

# List in markdown format
cargo test-catalog list --format md

# Include full documentation
cargo test-catalog list --long

# Filter by tag (AND semantics for multiple tags)
cargo test-catalog list --tag smoke
cargo test-catalog list --tag auth --tag smoke

# Filter by package
cargo test-catalog list --package my_crate

# Filter by target
cargo test-catalog list --target test
cargo test-catalog list --target test:integration_tests
```

### Export the Catalog

Export the catalog to JSON or plain text for CI integration or reporting:

```bash
# Export to stdout (JSON format)
cargo test-catalog export

# Export to file
cargo test-catalog export --out catalog.json

# Export in plain text format (one test per line)
cargo test-catalog export --format text

# Export with filters
cargo test-catalog export --tag smoke --out smoke-tests.json
```

The plain text format outputs one test per line with tab-separated ID and summary:

```
my_crate/lib:my_crate::tests::test_foo Verifies foo returns expected value
my_crate/lib:my_crate::tests::test_bar Checks bar handles edge cases
```

### Display Statistics

Show test suite statistics including counts and breakdowns:

```bash
# Human-readable statistics
cargo test-catalog stats

# JSON format for CI dashboards
cargo test-catalog stats --format json
```

Example output:

```
Test Suite Statistics
---------------------

Total tests: 3634
  Documented:   3634 (100.0%)
  Undocumented: 0 (0.0%)
  Ignored:      62

Tests by crate (top 20):
   450 ah-core
   320 ah-agents
   ...
```

### Lint Tests

Check tests for documentation issues and best practices:

```bash
# Run linter with human-readable output
cargo test-catalog lint

# Run linter with JSON output (for CI)
cargo test-catalog lint --format json

# Treat warnings as errors
cargo test-catalog lint --warnings-as-errors
```

## Common Mistakes and Fixes

The linter reports violations using these rule IDs:

| Rule     | Severity | Description                                 | Fix                                               |
| -------- | -------- | ------------------------------------------- | ------------------------------------------------- |
| **R001** | Error    | Test function has no doc comment            | Add a doc comment with at least a summary line    |
| **R002** | Warning  | Doc comment exists but missing summary line | Add a non-empty first line before any directives  |
| **R003** | Error    | Invalid tag slug format                     | Fix the tag to match `^[a-z0-9][a-z0-9_-]{0,31}$` |
| **R004** | Warning  | Duplicate tag in test                       | Remove the duplicate `@tag` directive             |

### R001: Missing Docs

**Problem:**

```rust
#[test]
fn test_something() { }  // No doc comment at all
```

**Fix:**

```rust
/// Verifies that something works correctly.
#[test]
fn test_something() { }
```

### R002: Missing Summary

**Problem:**

```rust
/// @tag smoke
#[test]
fn test_something() { }  // Has directives but no summary
```

**Fix:**

```rust
/// Verifies that something works correctly.
/// @tag smoke
#[test]
fn test_something() { }
```

### R003: Invalid Slug

**Problem:**

```rust
/// Test summary.
/// @tag My-Tag         // Uppercase not allowed
/// @tag slow test      // Spaces not allowed
/// @tag -starts-bad    // Cannot start with hyphen
#[test]
fn test_something() { }
```

**Fix:**

```rust
/// Test summary.
/// @tag my-tag
/// @tag slow-test
/// @tag starts-good
#[test]
fn test_something() { }
```

### R004: Duplicate Tags

**Problem:**

```rust
/// Test summary.
/// @tag smoke
/// @tag auth
/// @tag smoke          // Duplicate!
#[test]
fn test_something() { }
```

**Fix:**

```rust
/// Test summary.
/// @tag smoke
/// @tag auth
#[test]
fn test_something() { }
```

## Exit Codes

The lint command uses standard exit codes:

| Code | Meaning                                                     |
| ---- | ----------------------------------------------------------- |
| 0    | Success - no violations found                               |
| 1    | Violations - one or more lint issues detected               |
| 2    | Tool error - internal error (e.g., failed to parse catalog) |

Both errors and warnings cause exit code 1 by default.

## Best Practices

1. **Document all tests**: Every test should have a summary explaining its purpose.

2. **Use meaningful tags**: Choose tags that help with test organization and filtering.

3. **Link to specs**: For tests that verify specific requirements, include `@spec` references.

4. **Run lint in CI**: Add `cargo test-catalog lint` to your CI pipeline to catch documentation issues early.

5. **Keep summaries concise**: The summary line appears in reports and listings; keep it under 80 characters.

6. **Use consistent tag vocabulary**: Establish team conventions for common tags and stick to them.

## Nextest Filtering

The test catalog integrates with [nextest](https://nexte.st/) to enable running specific tests based on catalog metadata. The `nextest-filter` subcommand generates filter expressions compatible with `cargo nextest run -E`.

### Generate Filter Expressions

```bash
# Generate a filter for tests with a specific tag
cargo test-catalog nextest-filter --tag slow

# Generate a filter for multiple tags (AND semantics)
cargo test-catalog nextest-filter --tag slow --tag integration

# Generate a filter for external YAML tests only
cargo test-catalog nextest-filter --external-only

# Generate a filter for rustdoc tests only
cargo test-catalog nextest-filter --rustdoc-only

# Filter by package
cargo test-catalog nextest-filter --package my_crate --tag smoke
```

### Running Tests with nextest

The output of `nextest-filter` can be used directly with `cargo nextest run -E`:

```bash
# Run all tests with the "slow" tag
cargo nextest run -E "$(cargo test-catalog nextest-filter --tag slow)"

# Run only external YAML tests
cargo nextest run -E "$(cargo test-catalog nextest-filter --external-only)"

# Combine with other nextest filters
cargo nextest run -E "$(cargo test-catalog nextest-filter --tag smoke) & !test(/flaky/)"
```

### Filter Expression Format

The generated filter expressions use nextest's filter language:

- Single test: `test(/^ext::api_smoke$/)`
- Multiple tests: `(test(/^ext::api_smoke$/) | test(/^ext::db_migration$/))`
- No matches: `none()`

The patterns use anchored regex (`^...$`) to ensure exact test name matching.

### External Test Naming Convention

External tests defined in YAML files are run through a test harness that names them with an `ext::` prefix. For example:

- YAML test ID: `api_smoke`
- Harness test name: `ext::api_smoke`
- Filter pattern: `test(/^ext::api_smoke$/)`

This naming convention allows easy filtering of external tests versus rustdoc-discovered tests.

### Skipping External Tests in CI

External tests can declare `skip_in_ci` with a reason string. When the `CI` environment
variable is set, the test is skipped and the reason is recorded via the `ci-skip-tracker`
crate, so it appears in the PR skipped-tests report alongside regular Rust tests that use
the `skip_in_ci!` macro.

```yaml
tests:
  - id: fuse_integration
    command: ./test-fuse.sh
    skip_in_ci: FUSE daemon not available in CI runners
```

This is the YAML equivalent of the `skip_in_ci!("reason")` macro used in Rust tests. See
[how-to-skip-tests-in-CI.md](../contributors/how-to-skip-tests-in-CI.md) for the full
skip reporting mechanism.

### Concurrency Control for External Tests

External tests defined in YAML can declare concurrency constraints to prevent interference
when tests share resources (daemons, mount points, databases, etc.). The test harness uses
file-based locks (`flock`) to coordinate execution across threads and processes.

#### Serial Groups

Tests in the same `serial_group` run one at a time. Use this when tests share a stateful
resource and cannot safely run in parallel:

```yaml
tests:
  - id: db_migration_up
    command: ./test-db.sh
    args: ['--test', 'migration_up']
    serial_group: database

  - id: db_migration_down
    command: ./test-db.sh
    args: ['--test', 'migration_down']
    serial_group: database # Waits for db_migration_up to finish
```

Tests in _different_ serial groups can still run in parallel with each other.

#### Exclusive Tests

An `exclusive: true` test runs completely alone -- no other tests (including other exclusive
or serial-grouped tests) can execute at the same time:

```yaml
tests:
  - id: global_setup
    command: ./setup.sh
    exclusive: true # Blocks all other tests while running
```

#### Max Parallel

`max_parallel` limits the number of concurrent instances of a resource-heavy test:

```yaml
tests:
  - id: gpu_benchmark
    command: ./bench.sh
    max_parallel: 2 # At most 2 instances run simultaneously
```

#### Lock Storage

Lock files are stored in `$CARGO_TARGET_DIR/test-catalog-locks/` (or
`/tmp/cargo-test-catalog/locks/` when `CARGO_TARGET_DIR` is not set). They are
automatically released when the test finishes or the process exits.

#### Example: AgentHarborFS Sandbox Tests

All AgentHarborFS sandbox tests use `serial_group: agentharborfs-sandbox` because they share the same
FUSE daemon and mount infrastructure. See `tests/catalog/agentharborfs-sandbox.yml` for a
real-world example.

### Typical Workflow

1. **List available tests and tags**:

   ```bash
   cargo test-catalog list --tag slow
   ```

2. **Run filtered tests with nextest**:

   ```bash
   cargo nextest run -E "$(cargo test-catalog nextest-filter --tag slow)"
   ```

3. **Combine with CI pipelines**:
   ```yaml
   # Example GitHub Actions step
   - name: Run slow tests
     run: |
       cargo nextest run -E "$(cargo test-catalog nextest-filter --tag slow)"
   ```

## Infrastructure Integration

### Just Targets

The following `just` targets are available for test catalog operations:

```bash
# Lint test documentation
just lint-test-catalog

# List tests (supports filtering arguments)
just list-test-catalog [--tag smoke] [--format json]

# Export catalog to JSON
just export-test-catalog [--out catalog.json]

# Export catalog to plain text
just export-test-catalog-text [--out tests.txt]

# Display test suite statistics
just stats-test-catalog

# Display statistics in JSON format
just stats-test-catalog-json

# Run tests with sharding (for CI parallelization)
just test-rust-shard <shard> <total>  # e.g., just test-rust-shard 1 3
```

### CI Integration

For CI pipelines, use sharded test execution to parallelize across runners:

```bash
# Run shard 1 of 3 total shards
just test-rust-shard 1 3
```

The shard count can be platform-specific based on available CI runners.

## Migrating Existing Tests

This section guides you through adding documentation to existing test functions to integrate with the test catalog.

### Step 1: Run the Linter

First, run the linter to identify undocumented tests:

```bash
just lint-test-catalog
```

The linter will report violations like:

```text
src/lib.rs:42 [ERROR] R001: Test function has no doc comment (test_my_function)
src/auth.rs:15 [WARN] R002: Doc comment exists but missing summary line (test_login)
```

### Step 2: Add Documentation

For each violation, add appropriate documentation:

**Before (R001 - no docs):**

```rust
#[test]
fn test_my_function() {
    // test implementation
}
```

**After:**

```rust
/// Verifies that my_function returns the expected result for valid input.
#[test]
fn test_my_function() {
    // test implementation
}
```

### Step 3: Add Tags for Organization

Consider adding tags to group related tests:

```rust
/// Verifies user authentication with valid credentials.
/// @tag auth
/// @tag smoke
#[test]
fn test_auth_valid_credentials() { }
```

### Step 4: Link to Specifications

For tests that verify specific requirements, add spec references:

```rust
/// Verifies branch creation follows the AgentHarborFS specification.
/// @tag agentharborfs
/// @spec specs/AgentHarborFS/Control-Plane.md#R3.2
#[test]
fn test_branch_creation() { }
```

### Step 5: Iterative Approach

For large codebases, migrate incrementally:

1. **Start with new tests**: Require documentation for all new tests
2. **Critical modules first**: Document tests in core functionality modules
3. **Use grep to find undocumented tests**: `just lint-test-catalog 2>&1 | grep R001`
4. **Track progress**: Re-run the linter periodically to see improvement

### Migration Checklist

- [ ] Run initial lint: `just lint-test-catalog`
- [ ] Document tests with R001 violations (no docs)
- [ ] Fix R002 violations (missing summary)
- [ ] Fix R003 violations (invalid tags)
- [ ] Remove R004 violations (duplicate tags)
- [ ] Add appropriate tags for filtering
- [ ] Add spec references for requirement traceability
- [ ] Configure CI to run `just lint-test-catalog`

## Recommended Tag Conventions

Based on common patterns in the codebase, the following tag conventions are recommended:

### Test Type Tags

| Tag           | Description                                    | Example Use Case                 |
| ------------- | ---------------------------------------------- | -------------------------------- |
| `unit`        | Isolated unit tests with no external deps      | Testing pure functions           |
| `integration` | Tests that integrate multiple components       | Testing service interactions     |
| `e2e`         | End-to-end tests through the entire system     | Full workflow tests              |
| `golden`      | Tests that compare output against golden files | Snapshot/output comparison tests |

### Characteristic Tags

| Tag      | Description                             | Example Use Case             |
| -------- | --------------------------------------- | ---------------------------- |
| `smoke`  | Quick tests for basic functionality     | CI smoke test suites         |
| `slow`   | Tests that take significant time to run | Performance or stress tests  |
| `flaky`  | Tests with known intermittent failures  | Tests needing retry logic    |
| `serial` | Tests that cannot run in parallel       | Tests using shared resources |

### Feature Area Tags

| Tag        | Description                      | Example Use Case              |
| ---------- | -------------------------------- | ----------------------------- |
| `auth`     | Authentication and authorization | Login, token validation tests |
| `api`      | API endpoint tests               | REST/gRPC endpoint tests      |
| `database` | Tests requiring database access  | Repository, query tests       |
| `fs`       | Filesystem operation tests       | File I/O, path handling tests |
| `network`  | Tests requiring network access   | HTTP client tests             |
| `sandbox`  | Sandbox/isolation tests          | Security boundary tests       |
| `fuse`     | FUSE filesystem tests            | AgentHarborFS FUSE tests      |
| `cli`      | Command-line interface tests     | CLI argument parsing tests    |
| `tui`      | Terminal UI tests                | TUI component tests           |

### Priority Tags

| Tag          | Description                      | Example Use Case            |
| ------------ | -------------------------------- | --------------------------- |
| `regression` | Tests for previously fixed bugs  | Bug fix verification        |
| `critical`   | Tests for critical functionality | Must-pass tests for release |
| `validation` | Input validation tests           | Edge case handling tests    |

### Example Tag Usage

```rust
/// Verifies FUSE mount operation succeeds with valid configuration.
/// @tag fuse
/// @tag integration
/// @tag smoke
/// @spec specs/AgentHarborFS/FUSE-Operations.md#Mount
#[test]
fn test_fuse_mount_success() { }

/// Verifies authentication token validation rejects expired tokens.
/// @tag auth
/// @tag unit
/// @tag critical
/// @spec specs/Auth/Token-Validation.md#Expiry
#[test]
fn test_token_validation_expired() { }

/// Stress test for concurrent file operations (takes ~2 minutes).
/// @tag fs
/// @tag slow
/// @tag e2e
#[test]
#[ignore]
fn test_concurrent_file_stress() { }
```

### Configuring Tag Taxonomy

For strict tag enforcement, configure a taxonomy in `test_catalog.toml`. This one
approves exactly the recommended tags above:

```toml
[taxonomy]
tags = [
    "unit",
    "integration",
    "e2e",
    "golden",
    "smoke",
    "slow",
    "flaky",
    "serial",
    "auth",
    "api",
    "database",
    "fs",
    "network",
    "sandbox",
    "fuse",
    "cli",
    "tui",
    "regression",
    "critical",
    "validation",
]

[defaults]
require_known_tags = true  # Enable R005 rule
require_tags = true        # Enable R006 rule
```

This will flag any tests using tags not in the approved list (R005) and tests without any tags (R006).

## References

- Directive format inspired by JSDoc and similar documentation systems
- Tag slug validation pattern: `^[a-z0-9][a-z0-9_-]{0,31}$`
- Catalog schema version: 1
- [Nextest filter documentation](https://nexte.st/docs/filtersets/reference/)
- [Nextest partitioning documentation](https://nexte.st/docs/running/partitioning/)
