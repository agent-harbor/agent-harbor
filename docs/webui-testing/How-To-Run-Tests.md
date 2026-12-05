# How to Run Tests for WebUI

This guide covers how to run different types of tests and interpret results.

## Table of Contents

- [Prerequisites](#prerequisites)
- [Quick Reference](#quick-reference)
- [Running Unit Tests](#running-unit-tests)
- [Running Scenario Tests](#running-scenario-tests)
- [Running E2E Tests](#running-e2e-tests)
- [Running Accessibility Tests](#running-accessibility-tests)
- [Running Performance Tests](#running-performance-tests)
- [Running All Tests](#running-all-tests)
- [Test Filtering](#test-filtering)
- [Debug Mode](#debug-mode)
- [Understanding Test Output](#understanding-test-output)
- [CI/CD Integration](#cicd-integration)

## Prerequisites

### 1. Enter Nix Development Environment

All test commands should be run from within the Nix development shell:

```bash
# From the repository root
cd /home/zahary/blocksense/agent-harbor/webui
nix develop
```

The Nix shell provides:

- Node.js and yarn
- Playwright browsers (automatically configured)
- Rust toolchain (for mock-server)
- All required dependencies

### 2. Install Dependencies

```bash
# Install all workspace dependencies
yarn install

# Build necessary packages
just webui-build
just webui-build-mock
```

## Quick Reference

| Command                    | Description                 | Time  | Test Count |
| -------------------------- | --------------------------- | ----- | ---------- |
| `just webui-test-unit`     | All unit/integration tests  | <10s  | 192 tests  |
| `just webui-test-scenario` | Scenario-driven tests       | <30s  | 30 tests   |
| `just webui-test-e2e`      | Full Playwright E2E suite   | <2min | 100+ tests |
| `just webui-test-a11y`     | Accessibility tests only    | <1min | 15 tests   |
| `just webui-test-perf`     | Performance tests only      | <2min | 10 tests   |
| `just webui-test-all`      | All test suites in sequence | <5min | 300+ tests |

### Fast Iteration Commands

```bash
# Run single test file
just webui-test-unit src/state/__tests__/draft-autosave-comprehensive.test.ts

# Run tests matching pattern
just webui-test-e2e --grep "SSE"

# Run with headed browser (visible)
just webui-test-headed

# Run in debug mode
just webui-test-debug

# View test reports
just webui-test-report
```

## Running Unit Tests

Unit tests include service tests, store tests, and integration tests. They run in Node.js with jsdom (no browser required).

### Run All Unit Tests

```bash
just webui-test-unit
```

**Example output** (its shape; the files, counts and times vary):

```
 ✓ webui/app/src/services/clock.test.ts (2 tests) 45ms
 ✓ webui/app/src/services/api-client.test.ts (1 test) 12ms
 ✓ webui/app/src/services/sse-manager.test.ts (14 tests) 123ms
 ✓ webui/app/src/state/__tests__/live-store.test.ts (12 tests) 234ms
 ✓ webui/app/src/state/__tests__/draft-autosave-comprehensive.test.ts (21 tests) 567ms

Test Files  17 passed (17)
     Tests  192 passed (192)
  Start at  10:30:00
  Duration  2.3s (transform 450ms, setup 0ms, collect 1.2s, tests 890ms)
```

### Run Single Test File

```bash
just webui-test-unit src/state/__tests__/draft-autosave-comprehensive.test.ts
```

### Run Tests with Watch Mode

For active development:

```bash
cd webui/app
yarn test:watch
```

This will:

- Watch for file changes
- Re-run related tests automatically
- Provide interactive filtering

### Run Tests with Coverage

```bash
cd webui/app
yarn test:coverage
```

Coverage report will be generated in `webui/app/coverage/`.

## Running Scenario Tests

Scenario tests verify complex E2E flows using YAML scenarios with the Rust mock-server.

### Run All Scenario Tests

```bash
just webui-test-scenario
```

**Example output** (its shape; the files, counts and times vary):

```
 ✓ webui/app/src/test/__tests__/scenario-infrastructure.test.ts (10 tests) 234ms
 ✓ webui/app/src/test/__tests__/e2e-scenario-tests.test.ts (20 tests) 1.2s

Test Files  2 passed (2)
     Tests  30 passed (30)
  Duration  1.5s
```

### Run Single Scenario Test

```bash
just webui-test-unit src/test/__tests__/e2e-scenario-tests.test.ts
```

### Debug Scenario Execution

Enable verbose logging:

```bash
DEBUG=scenario:* just webui-test-scenario
```

## Running E2E Tests

E2E tests run the full application in real browsers (Chromium, Firefox, WebKit).

### Run All E2E Tests

```bash
just webui-test-e2e
```

This will:

1. Build and start the mock server (port 3001)
2. Build and start the SSR server (port 3002)
3. Run Playwright tests
4. Clean up servers

**Example output** (its shape; the files, counts and times vary):

```
Starting servers...
✓ Mock server ready on port 3001
✓ SSR server ready on port 3002

Running 107 tests using 4 workers

  ✓ task-creation-flow.spec.ts:12:5 › creates task successfully (2.3s)
  ✓ task-creation-flow.spec.ts:34:5 › shows save indicator during autosave (1.8s)
  ✓ sse-live-updates.spec.ts:15:5 › updates activity rows from SSE (3.2s)
  ...

  107 passed (1.8m)

Stopping servers...
```

### Run Specific E2E Test File

```bash
just webui-test tests/sse-live-updates.spec.ts
```

### Run Tests in Specific Browser

```bash
# Chromium only (default)
just webui-test-e2e --project=chromium

# Firefox
just webui-test-e2e --project=firefox

# WebKit
just webui-test-e2e --project=webkit

# All browsers
just webui-test-e2e --project=chromium --project=firefox --project=webkit
```

### Run in Headed Mode (Visible Browser)

Useful for debugging:

```bash
just webui-test-headed
```

### Run in Debug Mode

Opens Playwright Inspector for step-by-step debugging:

```bash
just webui-test-debug
```

In debug mode:

- Click "Run" to execute step by step
- Hover over elements to see locators
- Use browser DevTools for inspection
- Set breakpoints with `await page.pause()`

### Run in UI Mode

Interactive test runner:

```bash
just webui-test-ui
```

Features:

- Run tests interactively
- See live browser preview
- Time travel through test steps
- Filter and search tests

## Running Accessibility Tests

Run only accessibility tests:

```bash
just webui-test-a11y
```

This runs tests tagged with `@accessibility` or in the `accessibility.spec.ts` file.

**Example output** (its shape; the files, counts and times vary):

```
 ✓ accessibility.spec.ts:10:5 › task feed has no violations (1.2s)
 ✓ accessibility.spec.ts:23:5 › keyboard navigation works (0.9s)
 ✓ accessibility.spec.ts:45:5 › screen reader announcements (1.1s)
 ✓ accessibility.spec.ts:67:5 › high contrast mode (0.8s)

  15 passed (12.3s)
```

### View Accessibility Violations

If violations are found, the report includes:

- Rule ID and description
- Impact level (critical, serious, moderate, minor)
- Affected elements with selectors
- Suggested fixes

## Running Performance Tests

Run only performance tests:

```bash
just webui-test-perf
```

**Example output** (its shape; the files, counts and times vary):

```
 ✓ performance-tests.spec.ts:15:5 › TTI under 2s on 3G Fast (4.2s)
   ├─ TTI: 1,847ms ✓
 ✓ performance-tests.spec.ts:45:5 › SSE latency under 300ms (2.8s)
   ├─ Average latency: 234ms ✓
 ✓ performance-tests.spec.ts:78:5 › Memory leak < 10MB (12.5s)
   ├─ Heap increase: 3.2MB ✓

  10 passed (45.2s)
```

## Running All Tests

Run all test suites in sequence:

```bash
just webui-test-all
```

This runs:

1. Unit tests (~10s)
2. Scenario tests (~30s)
3. E2E tests (~2min)
4. Accessibility tests (~1min)
5. Performance tests (~2min)

**Total time**: ~5 minutes

## Test Filtering

### By Test Name

```bash
# Run tests matching "autosave"
just webui-test-e2e --grep "autosave"

# Run tests NOT matching "slow"
just webui-test-e2e --grep-invert "slow"
```

### By File Pattern

```bash
# Run all SSE-related test files
just webui-test tests/sse-*.spec.ts

# Run multiple specific files
just webui-test tests/sse-live-updates.spec.ts tests/tom-select-customization.spec.ts
```

### By Project

Playwright tests are organized into projects:

```bash
# API tests only (no browser)
just webui-test-api

# Infrastructure tests
just webui-test --project=infrastructure-tests

# Browser tests only
just webui-test --project=browser-tests

# Build tooling tests
just webui-test --project=build-tooling-tests
```

### By Tag

Tag tests with comments:

```typescript
test('creates task @smoke', async ({ page }) => {
  // Test code
});

test('handles network errors @error-handling', async ({ page }) => {
  // Test code
});
```

Run tagged tests:

```bash
just webui-test-e2e --grep "@smoke"
just webui-test-e2e --grep "@error-handling"
```

## Debug Mode

### Enable Verbose Logging

```bash
# Playwright verbose logs
DEBUG=pw:api just webui-test-e2e

# WebUI test logs
DEBUG=webui:* just webui-test-e2e

# All debug logs
DEBUG=* just webui-test-e2e
```

### Run Single Test in Debug

```bash
just webui-test-debug --grep "creates task successfully"
```

### Inspect Test Logs

All tests automatically save comprehensive logs:

```bash
# Find latest test run
LATEST_RUN=$(ls -td test-results/logs/test-run-* | head -1)

# View server logs
cat "$LATEST_RUN/mock-server.log"
cat "$LATEST_RUN/ssr-server.log"

# Search for errors
grep "\[PAGE_ERROR\]" test-results/logs/*.log
grep "\[BROWSER_CONSOLE_ERROR\]" test-results/logs/*.log
grep "\[REQUEST_FAILED\]" test-results/logs/*.log
```

### Trace Viewer

View detailed test traces:

```bash
# Run with trace
just webui-test-e2e --trace on

# View trace
npx playwright show-trace test-results/trace.zip
```

The trace viewer shows:

- Screenshots of each action
- Network activity
- Console logs
- DOM snapshots
- Timing information

## Understanding Test Output

### Successful Test Run

```
 ✓ test-file.spec.ts:10:5 › test name (234ms)
```

- ✓ = Test passed
- 234ms = Execution time

### Failed Test

```
 ✗ test-file.spec.ts:25:5 › test name (567ms)

  Error: expect(received).toBe(expected)

  Expected: "saved"
  Received: "unsaved"

    at test-file.spec.ts:30:45
```

Failed tests show:

- Error message
- Expected vs actual values
- File and line number

### Flaky Test

```
 ⚠ test-file.spec.ts:40:5 › test name (retry 1 of 3)
 ✓ test-file.spec.ts:40:5 › test name (retry 2 of 3)
```

⚠ indicates test passed on retry (potential flakiness).

### Skipped Test

```
 ⏭ test-file.spec.ts:55:5 › test name (skipped)
```

Test was skipped (using `test.skip` or `test.fixme`).

### Test Summary

```
Test Files  17 passed (17)
     Tests  192 passed (192)
  Start at  10:30:00
  Duration  2.3s
```

## Viewing Test Reports

### Playwright HTML Report

```bash
just webui-test-report
```

Opens interactive HTML report showing:

- Test results with screenshots/videos
- Test duration and retries
- Failure details with stack traces
- Network activity and console logs

### Vitest HTML Report

```bash
cd webui/app
yarn test:coverage
open coverage/index.html
```

Shows code coverage metrics:

- Line coverage
- Branch coverage
- Function coverage
- Uncovered lines highlighted

## CI/CD Integration

### Running in CI

Tests are designed to run in CI with no modifications:

```bash
# CI environment variables
CI=true just webui-test-all
```

### GitHub Actions Integration

The repository includes `.github/workflows/webui-tests.yml`:

```yaml
- name: Run unit tests
  run: just webui-test-unit
  timeout-minutes: 2

- name: Run E2E tests
  run: just webui-test-e2e
  timeout-minutes: 5
```

### Viewing CI Test Results

After CI runs:

1. Go to Actions tab in GitHub
2. Click on the workflow run
3. Download artifacts:
   - `playwright-report` - E2E test results
   - `vitest-coverage` - Unit test coverage

## Troubleshooting

### Tests Fail to Start

```bash
# Check Nix shell is active
echo $IN_NIX_SHELL  # Should output "1"

# Reinstall dependencies
yarn install

# Rebuild packages
just webui-build
just webui-build-mock
```

### Port Conflicts

```bash
# Check for processes on ports 3001-3002
lsof -i :3001
lsof -i :3002

# Kill processes if found
kill -9 $(lsof -t -i :3001)
kill -9 $(lsof -t -i :3002)
```

### Playwright Browser Issues

```bash
# Verify Playwright browsers are available
echo $PLAYWRIGHT_BROWSERS_PATH

# Should point to Nix store
# If not set, exit and re-enter nix develop
```

### Test Timeouts

Increase timeout for slow tests:

```typescript
test('slow test', async ({ page }) => {
  test.setTimeout(60000); // 60s timeout
  // Test code
});
```

### Flaky Tests

If tests are flaky:

1. Check if using real time instead of TestClock
2. Add proper waits for async operations
3. Use `waitForTimeout` as last resort
4. Review test logs for race conditions

For more troubleshooting help, see [Troubleshooting Guide](./Troubleshooting-Guide.md).

## Advanced Usage

### Parallel Execution

Run tests in parallel:

```bash
# Use 4 workers (default)
just webui-test-e2e

# Use 8 workers
just webui-test-e2e --workers 8

# Use 1 worker (serial execution)
just webui-test-e2e --workers 1
```

### Update Snapshots

Update visual regression baselines:

```bash
just webui-test-e2e --update-snapshots
```

### Test Specific Browser Size

```bash
# Mobile viewport
just webui-test-e2e --project=mobile

# Tablet viewport
just webui-test-e2e --project=tablet

# Desktop viewport (default)
just webui-test-e2e --project=desktop
```

### Record Video

```bash
# Record video on failure
just webui-test-e2e --video on-failure

# Record all tests
just webui-test-e2e --video on
```

Videos are saved in `test-results/`.

## Next Steps

- Read [How to Write Tests](./How-To-Write-Tests.md) to add new tests
- Read [Troubleshooting Guide](./Troubleshooting-Guide.md) when tests fail
- Read [Best Practices](./Best-Practices.md) for maintaining test quality
