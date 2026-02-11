# WebUI Testing Troubleshooting Guide

This guide helps you diagnose and fix common test failures and issues.

## Table of Contents

- [General Troubleshooting Strategy](#general-troubleshooting-strategy)
- [Common Error Messages](#common-error-messages)
- [Layer-Specific Issues](#layer-specific-issues)
- [Environment Issues](#environment-issues)
- [Test Flakiness](#test-flakiness)
- [Performance Issues](#performance-issues)
- [CI-Specific Issues](#ci-specific-issues)
- [Getting Help](#getting-help)

## General Troubleshooting Strategy

Follow this systematic approach when tests fail:

### 1. Identify the Layer

Determine which testing layer is failing:

```bash
# Layer 1: Service unit tests
just webui-test-unit src/services/*.test.ts

# Layer 2: Store unit tests
just webui-test-unit src/state/__tests__/*.test.ts

# Layer 3: Integration tests
just webui-test-unit src/state/__tests__/sse-streaming-integration.test.ts

# Layer 4: SSR tests
just webui-test-unit src/test/ssr-rendering.test.ts

# Layer 5: Scenario tests
just webui-test-scenario

# Layer 6: E2E tests
just webui-test-e2e

# Layer 7: Performance tests
just webui-test-perf
```

**Always test lower layers first** - if Layer 1 fails, Layers 2-7 will also fail.

### 2. Run Single Failing Test

Isolate the failing test:

```bash
# Run single test file
just webui-test-unit src/state/__tests__/draft-autosave-comprehensive.test.ts

# Run single test by name
just webui-test-e2e --grep "creates task successfully"
```

### 3. Check Test Logs

Examine comprehensive logs:

```bash
# Find latest test run
LATEST_RUN=$(ls -td test-results/logs/test-run-* | head -1)

# Check server logs
cat "$LATEST_RUN/mock-server.log"
cat "$LATEST_RUN/ssr-server.log"

# Search for errors
grep "\[PAGE_ERROR\]" test-results/logs/*.log
grep "\[BROWSER_CONSOLE_ERROR\]" test-results/logs/*.log
grep "\[REQUEST_FAILED\]" test-results/logs/*.log
```

### 4. Run in Debug Mode

Use debug mode for interactive investigation:

```bash
# Playwright debug mode
just webui-test-debug --grep "failing test name"

# Vitest debug mode
cd webui/app
node --inspect-brk node_modules/.bin/vitest run
```

### 5. Check Recent Changes

```bash
# Review recent commits affecting tests
git log --oneline -10 -- webui/

# See what changed in failing test
git diff HEAD~1 webui/app/src/state/__tests__/draft-autosave-comprehensive.test.ts
```

## Common Error Messages

### "TypeError: Cannot read property 'X' of undefined"

**Cause**: Accessing property on null/undefined object.

**Common locations**:

- Store not initialized
- Mock service not set up correctly
- Async operation not awaited

**Fix**:

```typescript
// Bad: Store might not be initialized
test('uses store', () => {
  expect(store.sessions[0].id).toBe('session1');
});

// Good: Wait for initialization
test('uses store', async () => {
  await store.initialize();
  expect(store.sessions[0].id).toBe('session1');
});

// Good: Check for null
test('uses store', async () => {
  await store.initialize();
  const session = store.sessions[0];
  expect(session).toBeDefined();
  expect(session.id).toBe('session1');
});
```

### "Error: Timeout waiting for element"

**Cause**: Element not appearing in browser within timeout.

**Common causes**:

- API response not mocked
- SSE event not triggered
- Network delay
- Race condition

**Fix**:

```typescript
// Bad: Default timeout too short
await expect(page.locator('[data-testid="session-card"]')).toBeVisible();

// Good: Increase timeout
await expect(page.locator('[data-testid="session-card"]')).toBeVisible({
  timeout: 10000, // 10s
});

// Good: Wait for API call first
await page.waitForResponse('**/api/v1/tasks');
await expect(page.locator('[data-testid="session-card"]')).toBeVisible();

// Good: Mock API response
await page.route('**/api/v1/tasks', route => {
  route.fulfill({
    status: 200,
    body: JSON.stringify({ session_id: 'session1' }),
  });
});
```

### "Expected 'saved' but received 'unsaved'"

**Cause**: Draft autosave didn't complete before assertion.

**Common causes**:

- Not waiting for debounce (500ms)
- TestClock not advanced
- Not waiting for async flush

**Fix**:

```typescript
// Bad: Not advancing time
test('saves draft', () => {
  store.updateDraftLocal('draft1', { prompt: 'Hello' });
  expect(store.getDraft('draft1')?.saveState).toBe('saved'); // ❌ Fails
});

// Good: Advance TestClock
test('saves draft', async () => {
  store.updateDraftLocal('draft1', { prompt: 'Hello' });

  // Advance past debounce
  clock.advance(600);
  await clock.flush();

  expect(store.getDraft('draft1')?.saveState).toBe('saved'); // ✓ Passes
});
```

### "Port 3001 already in use"

**Cause**: Previous test run didn't clean up servers.

**Fix**:

```bash
# Kill processes on ports
kill -9 $(lsof -t -i :3001)
kill -9 $(lsof -t -i :3002)

# Or restart the ports
just webui-test-api  # Automatically handles cleanup
```

**Prevention**:

- Always use `just` commands (they handle cleanup)
- Don't manually start servers for tests
- Use `timeout` if manually running servers

### "ECONNREFUSED: Connection refused"

**Cause**: Test trying to connect to server that isn't running.

**Common causes**:

- Mock server not started
- SSR server not started
- Port mismatch

**Fix**:

```bash
# Check if servers are running
lsof -i :3001  # Mock server
lsof -i :3002  # SSR server

# Use just commands (they start servers automatically)
just webui-test-e2e  # Starts both servers
```

**For unit tests**: Should never connect to real servers

```typescript
// Bad: Real HTTP in unit test
test('fetches sessions', async () => {
  const sessions = await fetch('http://localhost:3001/api/v1/sessions');
  // ❌ Will fail if server not running
});

// Good: Mock service
test('fetches sessions', async () => {
  mockApi.sessions = [{ id: 'session1' }];
  const sessions = await store.listSessions();
  expect(sessions).toHaveLength(1);
});
```

### "Test timeout after 5000ms"

**Cause**: Test took longer than timeout limit.

**Common causes**:

- Waiting for something that never happens
- Infinite loop
- Deadlock in async code

**Fix**:

```typescript
// Increase timeout for specific test
test('slow operation', async () => {
  test.setTimeout(30000); // 30s
  // Test code
});

// Or in beforeEach for all tests
beforeEach(() => {
  test.setTimeout(10000); // 10s for all tests
});
```

**Debug timeout**:

```typescript
// Add logging to find where it hangs
test('my test', async () => {
  console.log('Step 1');
  await store.initialize();

  console.log('Step 2');
  await store.createTask('Test');

  console.log('Step 3'); // If this doesn't print, issue is in Step 2
  // ...
});
```

### "Snapshot mismatch"

**Cause**: Visual regression test detected UI changes.

**Fix**:

```bash
# Review the diff
just webui-test-report

# If change is intentional, update snapshots
just webui-test-e2e --update-snapshots

# If unintentional, fix the UI
```

## Layer-Specific Issues

### Layer 1-3: Unit/Integration Test Issues

#### Tests Pass in Isolation but Fail Together

**Cause**: Shared state between tests.

**Fix**:

```typescript
// Bad: Shared store instance
const store = new LiveStore(services);

describe('Tests', () => {
  test('test 1', () => {
    store.addSession({ id: 'session1' });
    expect(store.sessions).toHaveLength(1);
  });

  test('test 2', () => {
    // ❌ Fails because session1 still exists from test 1
    expect(store.sessions).toHaveLength(0);
  });
});

// Good: Fresh store for each test
describe('Tests', () => {
  let store: LiveStore;

  beforeEach(() => {
    store = new LiveStore(createMockServices());
  });

  test('test 1', () => {
    store.addSession({ id: 'session1' });
    expect(store.sessions).toHaveLength(1);
  });

  test('test 2', () => {
    // ✓ Passes because store is fresh
    expect(store.sessions).toHaveLength(0);
  });
});
```

#### TestClock Not Working

**Cause**: Using real time instead of TestClock.

**Fix**:

```typescript
// Bad: Using Date.now() directly
const now = Date.now();

// Good: Using TestClock service
const now = await clock.now();

// Bad: Using setTimeout directly
setTimeout(() => console.log('done'), 1000);

// Good: Using TestClock setTimeout
const handle = await clock.setTimeout(() => console.log('done'), 1000);
clock.advance(1000); // Control when it fires
```

#### Mock Services Not Called

**Cause**: Store not using injected services.

**Fix**:

```typescript
// Verify mock is used
test('calls API', async () => {
  const mockApi = new MockApiClient();
  mockApi.sessions = [{ id: 'session1' }];

  const store = new LiveStore({
    clock: new TestClock(),
    apiClient: mockApi,
    sseManager: new MockSSEManager(),
    storage: new MockStorage(),
  });

  await store.listSessions();

  // Verify mock was called
  expect(mockApi.listSessionsCalled).toBe(true);
});
```

### Layer 5: Scenario Test Issues

#### Scenario File Not Found

**Cause**: Incorrect path to YAML scenario.

**Fix**:

```typescript
// Bad: Relative path
const scenario = await loadScenario('./scenarios/test.yaml');

// Good: Absolute path from repo root
const scenario = await loadScenario('tests/scenarios/webui/test.yaml');
```

#### Scenario Timeline Not Executing

**Cause**: TestClock not being advanced.

**Fix**:

```typescript
// Scenario runner must advance clock
const result = await runScenario(scenario, {
  clock,
  autoAdvanceClock: true, // Enable automatic time advancement
});
```

#### Scenario Assertions Failing

**Cause**: State doesn't match expected values.

**Fix**:

```yaml
# Add more detailed assertions
- at: 3s
  assertion:
    description: "Session appears in list"
    check: sessions.length == 1
    # Add more checks
    check: sessions[0].status == "active"
    check: sessions[0].prompt == "Test prompt"
```

### Layer 6: E2E Test Issues

#### Element Not Found

**Cause**: Selector doesn't match any elements.

**Fix**:

```typescript
// Bad: Brittle selector
await page.click('button');

// Good: data-testid selector
await page.click('[data-testid="go-button"]');

// Debug: Check what selectors are available
const html = await page.content();
console.log(html);

// Or use Playwright Inspector
await page.pause();
```

#### Test Passes Locally but Fails in CI

**Cause**: Timing differences, viewport size, or environment.

**Fix**:

```typescript
// Add explicit waits
await page.waitForLoadState('networkidle');
await page.waitForSelector('[data-testid="session-card"]');

// Use consistent viewport
test.use({ viewport: { width: 1920, height: 1080 } });

// Increase timeouts for CI
test.setTimeout(30000);
```

#### Network Requests Not Mocked

**Cause**: Test making real HTTP calls.

**Fix**:

```typescript
// Mock all API calls
test.beforeEach(async ({ page }) => {
  await page.route('**/api/v1/**', route => {
    route.fulfill({
      status: 200,
      body: JSON.stringify({
        /* mock data */
      }),
    });
  });
});
```

### Layer 7: Performance Test Issues

#### Performance Metrics Not Meeting Targets

**Cause**: Application slower than expected.

**Fix**:

```typescript
// 1. Check if network throttling is too aggressive
const client = await context.newCDPSession(page);
await client.send('Network.emulateNetworkConditions', {
  downloadThroughput: (1.6 * 1024 * 1024) / 8, // Adjust bandwidth
  latency: 150, // Adjust latency
});

// 2. Profile the application
const profile = await page.evaluate(() => {
  return JSON.stringify(performance.getEntries());
});
console.log('Performance entries:', profile);

// 3. Check for blocking resources
await page.evaluate(() => {
  const resources = performance.getEntriesByType('resource');
  const blocking = resources.filter(r => r.duration > 1000);
  console.log('Blocking resources:', blocking);
});
```

#### Memory Leaks Detected

**Cause**: Components not cleaning up properly.

**Fix**:

```typescript
// 1. Add cleanup in components
onCleanup(() => {
  subscription.unsubscribe();
  clearInterval(intervalId);
});

// 2. Force garbage collection in test
await page.evaluate(() => {
  if (global.gc) global.gc();
});

// 3. Check for event listener leaks
await page.evaluate(() => {
  const listeners = getEventListeners(window);
  console.log('Active listeners:', listeners);
});
```

## Environment Issues

### Nix Shell Not Active

**Symptom**: Commands not found, wrong node version, missing dependencies.

**Fix**:

```bash
# Check if in Nix shell
echo $IN_NIX_SHELL  # Should output "1"

# If not, enter Nix shell
nix develop

# Verify tools are available
which node
which yarn
echo $PLAYWRIGHT_BROWSERS_PATH
```

### Playwright Browsers Missing

**Symptom**: "Executable doesn't exist" error.

**Fix**:

```bash
# Verify PLAYWRIGHT_BROWSERS_PATH is set
echo $PLAYWRIGHT_BROWSERS_PATH

# Should point to Nix store like:
# /nix/store/...-playwright-driver-browsers-1.40.0/...

# If not set, exit and re-enter nix develop
exit
nix develop
```

### Dependency Version Mismatch

**Symptom**: Module not found, type errors, unexpected behavior.

**Fix**:

```bash
# Clear yarn cache
yarn cache clean

# Reinstall dependencies
rm -rf node_modules
yarn install

# Rebuild packages
just webui-build
just webui-build-mock
```

### Port Conflicts

**Symptom**: "EADDRINUSE: address already in use".

**Fix**:

```bash
# Find process using port
lsof -i :3001

# Kill process
kill -9 <PID>

# Or kill all on port
kill -9 $(lsof -t -i :3001)
```

## Test Flakiness

### Random Failures

**Symptom**: Test passes sometimes, fails sometimes.

**Common causes**:

1. Race conditions
2. Using real time instead of TestClock
3. Not waiting for async operations
4. Shared state between tests

**Fix**:

```typescript
// 1. Use TestClock
const clock = new TestClock();
clock.advance(500);
await clock.flush();

// 2. Add proper waits
await page.waitForResponse('**/api/v1/**');
await page.waitForSelector('[data-testid="element"]');

// 3. Isolate tests
beforeEach(() => {
  // Reset all state
});

// 4. Make assertions more resilient
await expect(async () => {
  const text = await element.textContent();
  expect(text).toContain('expected');
}).toPass({
  timeout: 5000,
  intervals: [100, 250, 500],
});
```

### Timing-Dependent Failures

**Symptom**: Test fails when system is slow or under load.

**Fix**:

```typescript
// Bad: Hard-coded timeout
await page.waitForTimeout(1000);
expect(element).toBeVisible();

// Good: Wait for condition
await page.waitForSelector('[data-testid="element"]', {
  state: 'visible',
  timeout: 5000,
});

// Good: Use TestClock for unit tests
clock.advance(1000);
await clock.flush();
```

## Performance Issues

### Tests Running Slowly

**Symptom**: Test suite takes too long.

**Optimization strategies**:

```bash
# 1. Run tests in parallel
just webui-test-e2e --workers 8

# 2. Run only affected tests
just webui-test-unit src/state/__tests__/live-store.test.ts

# 3. Skip slow tests during development
test.skip('slow test', async () => {
  // ...
})

# 4. Use test.concurrent for independent tests
test.concurrent('test 1', async () => {
  // ...
})

test.concurrent('test 2', async () => {
  // ...
})
```

### Memory Issues

**Symptom**: Tests crash with "JavaScript heap out of memory".

**Fix**:

```bash
# Increase Node.js memory
NODE_OPTIONS=--max-old-space-size=4096 just webui-test-unit

# Or in package.json
{
  "scripts": {
    "test": "NODE_OPTIONS=--max-old-space-size=4096 vitest"
  }
}
```

## CI-Specific Issues

### Tests Pass Locally but Fail in CI

**Common causes**:

1. Different environment variables
2. Different timezone
3. Different CPU/memory resources
4. Network differences

**Fix**:

```yaml
# Set environment variables
env:
  TZ: UTC
  CI: true
  NODE_ENV: test

# Increase timeout
timeout-minutes: 10

# Use consistent resources
runs-on: ubuntu-latest # Don't use small runners
```

### CI Artifacts Not Uploaded

**Symptom**: Can't view test reports from CI.

**Fix**:

```yaml
- name: Upload test results
  if: always() # Run even if tests fail
  uses: actions/upload-artifact@v4
  with:
    name: playwright-report
    path: webui/e2e-tests/playwright-report/
    retention-days: 30
```

### Flaky Tests in CI Only

**Symptom**: Tests always pass locally but randomly fail in CI.

**Fix**:

```typescript
// 1. Add retries for flaky tests
test.describe.configure({ retries: 2 });

// 2. Increase timeouts for CI
const timeout = process.env.CI ? 30000 : 10000;
test.setTimeout(timeout);

// 3. Add better error messages
await expect(element).toBeVisible({
  timeout: 10000,
  message: 'Session card should be visible after task creation',
});
```

## Getting Help

### View Test Reports

```bash
# Playwright HTML report
just webui-test-report

# Vitest coverage report
cd webui/app
yarn test:coverage
open coverage/index.html
```

### Check Documentation

- [WebUI Testing Architecture](../../specs/Public/WebUI-Testing-Architecture.md)
- [How to Write Tests](./How-To-Write-Tests.md)
- [How to Run Tests](./How-To-Run-Tests.md)
- [Best Practices](./Best-Practices.md)

### Enable Debug Logging

```bash
# All debug logs
DEBUG=* just webui-test-e2e

# Specific namespaces
DEBUG=webui:*,pw:api just webui-test-e2e
```

### Create Minimal Reproduction

When reporting issues:

1. Isolate the failing test
2. Remove unnecessary code
3. Include logs and screenshots
4. Specify environment (OS, Node version, etc.)

```typescript
// Minimal reproduction
import { test, expect } from '@playwright/test';

test('reproduction', async ({ page }) => {
  await page.goto('/');

  // Exact steps to reproduce
  await page.fill('[data-testid="draft-textarea"]', 'Test');
  await page.click('[data-testid="go-button"]');

  // What fails
  await expect(page.locator('[data-testid="session-card"]')).toBeVisible();
  // Error: Timeout 5000ms exceeded
});
```

### Ask for Help

If stuck after trying above steps:

1. Check existing issues on GitHub
2. Review git history for similar fixes
3. Ask in team chat with:
   - What you tried
   - Error message
   - Logs/screenshots
   - Minimal reproduction

## Preventive Measures

### Regular Maintenance

```bash
# Keep dependencies updated
yarn upgrade-interactive

# Check for outdated packages
just outdated

# Run full test suite regularly
just webui-test-all
```

### Code Review Checklist

When reviewing test changes:

- [ ] Tests use mock services (no real HTTP)
- [ ] Tests use TestClock (no real time)
- [ ] Tests are isolated (no shared state)
- [ ] Proper waits for async operations
- [ ] Meaningful test names and assertions
- [ ] Tests pass locally and in CI

### Monitoring Test Health

```bash
# Check test execution time trends
just webui-test-all --reporter=json > test-results.json

# Look for slow tests
grep '"duration"' test-results.json | sort -n | tail -10

# Look for flaky tests
# (tests that required retries)
grep '"retry"' test-results.json
```

## Summary

Key troubleshooting principles:

1. **Test lower layers first** - Unit → Integration → E2E
2. **Isolate the problem** - Run single failing test
3. **Check logs** - Comprehensive logging captures everything
4. **Use debug mode** - Interactive debugging is powerful
5. **Control time** - Use TestClock for deterministic tests
6. **Mock dependencies** - Never make real network calls
7. **Wait properly** - Use waitFor\* methods, not timeouts
8. **Keep tests isolated** - Fresh state for each test

Most test failures fall into these categories:

- Not waiting for async operations
- Not using TestClock
- Not mocking services properly
- Shared state between tests
- Timing/race conditions
