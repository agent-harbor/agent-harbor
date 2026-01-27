# WebUI Testing Architecture

## Overview

The Agent Harbor WebUI uses a multi-layered testing strategy with MVVM architecture, Effect.ts for side effects, and a programmable mock server for E2E tests. This document describes the testing architecture, best practices, and how to write effective tests.

## Architecture Layers

```
┌──────────────────────────────────────────────────────────┐
│                    E2E Tests                             │
│  (Playwright + Programmable Mock Server)                 │
│  - Browser-specific behavior                             │
│  - Visual regression                                     │
│  - Accessibility                                         │
│  - Integration flows                                     │
└────────────────┬─────────────────────────────────────────┘
                 │
┌────────────────▼─────────────────────────────────────────┐
│              Integration Tests                           │
│  (jsdom + Mock APIs)                                     │
│  - Component integration                                 │
│  - State management flows                                │
│  - API interactions                                      │
└────────────────┬─────────────────────────────────────────┘
                 │
┌────────────────▼─────────────────────────────────────────┐
│               Unit Tests                                 │
│  (Vitest + Pure Functions)                               │
│  - ViewModels (SolidJS + Effect.ts)                      │
│  - Models (pure state transitions)                       │
│  - Services (Effect.ts)                                  │
└──────────────────────────────────────────────────────────┘
```

## Testing Principles

1. **Test Pyramid**: Many unit tests, fewer integration tests, few E2E tests
2. **AAA Pattern**: Arrange-Act-Assert in every test
3. **Test Isolation**: Each test has independent state (no shared mocks)
4. **Parallel Execution**: Tests run concurrently without interference
5. **Deterministic**: Tests produce same results every time
6. **Fast Feedback**: Unit tests <10s, E2E tests <2min

## Programmable Mock Server

### Overview

The mock server provides a programmable REST API for E2E tests where each test can independently configure mock responses and state using unique tenant/project IDs for isolation.

### Key Features

- **Tenant Isolation**: Each test gets unique tenant_id/project_id
- **Request/Response Mocking**: Set up expected requests and responses
- **Stateful Resources**: Initialize sessions, drafts, etc.
- **Request Verification**: Capture and verify API calls
- **Parallel Safe**: Multiple tests run simultaneously without conflict

### Mock Control API Endpoints

```
POST   /__mock__/expect        Set up request/response expectation
POST   /__mock__/state         Initialize stateful resources
DELETE /__mock__/reset         Clear all mocks for a tenant
GET    /__mock__/requests      Retrieve captured requests
```

See [Mock-Server-Design.md](./Mock-Server-Design.md) for full API documentation.

## Writing Tests

### Unit Tests (ViewModels & Models)

**Location**: `app/src/<component>/__tests__/`

**Example**: ViewModel test
```typescript
import { test, expect } from 'vitest';
import { createSessionViewModel } from '../session-vm';

test('updates status when SSE event received', async () => {
  const testRuntime = createTestRuntime();
  const vm = createSessionViewModel('s1', initialState, testRuntime);

  // Emit mock SSE event
  await emitSSEEvent(testRuntime, {
    type: 'status_update',
    status: 'running'
  });

  expect(vm.state.status).toBe('running');
});
```

**Best Practices**:
- Test pure state transitions in Model layer
- Test reactive updates in ViewModel layer
- Use TestClock for deterministic time
- Mock Effect.ts services via Layers

### E2E Tests (Playwright)

**Location**: `e2e-tests/tests/`

**Example**: E2E test with mock server
```typescript
import { test, expect } from '@playwright/test';
import { MockServerClient } from '../test-helpers/mock-server';

test('displays running sessions in task feed', async ({ page }) => {
  // ========== ARRANGE ==========
  const mockServer = new MockServerClient();
  const context = mockServer.createTestContext('running-sessions');

  await context.setSessionsState([
    {
      id: 'session-1',
      status: 'running',
      prompt: 'Implement user authentication',
      vcs: {
        repo_url: 'https://github.com/test/repo',
        branch: 'feature/auth',
      },
    },
  ]);

  // ========== ACT ==========
  await page.goto(`/?${new URLSearchParams(context.getQueryParams())}`);

  // ========== ASSERT ==========
  const sessionCard = page.locator('[data-testid="task-card"]').first();
  await expect(sessionCard).toBeVisible();
  await expect(sessionCard).toContainText('Implement user authentication');

  // ========== CLEANUP ==========
  await context.cleanup();
});
```

**Best Practices**:
- Use `MockServerClient` for all test data setup
- Create unique `TestContext` per test
- Always call `context.cleanup()` in cleanup/finally
- Use `context.getQueryParams()` to pass tenant/project IDs
- Test only browser-specific behavior (not business logic)

## Test Organization

```
webui/
├── app/src/
│   ├── components/
│   │   └── task-feed/
│   │       ├── SessionCard.tsx
│   │       └── __tests__/
│   │           └── SessionCard.test.tsx      # Component unit tests
│   ├── viewmodel/
│   │   └── __tests__/
│   │       └── session-vm.test.ts            # ViewModel unit tests
│   └── model/
│       └── __tests__/
│           └── session.test.ts               # Model unit tests
└── e2e-tests/
    ├── tests/
    │   ├── task-feed.spec.ts                 # E2E tests
    │   ├── visual-regression.spec.ts         # Visual tests
    │   └── mock-api-example.spec.ts          # Example tests
    └── test-helpers/
        └── mock-server.ts                    # Mock server client
```

## Running Tests

### Unit Tests
```bash
just webui-test-unit
```

### E2E Tests
```bash
just webui-test-e2e
```

### All Tests
```bash
just webui-test
```

## Test Data Management

### Creating Test Data

**Simple Approach** (recommended):
```typescript
await context.setSessionsState([
  {
    id: 'session-1',
    status: 'running',
    prompt: 'Test task',
  },
]);
```

### Partial Session Objects

The `setSessionsState()` method accepts partial Session objects and fills in defaults:

- `id`: Auto-generated UUID if not provided
- `tenant_id`: Automatically set to context tenant
- `project_id`: Automatically set to context project
- `status`: Defaults to 'queued'
- `agent`: Defaults to `{ type: 'opencode-local', version: 'latest', count: 1 }`

## Parallel Test Execution

Tests can run in parallel using Playwright's `test.describe.parallel()`:

```typescript
test.describe.parallel('Session Management', () => {
  test('create session', async ({ page }) => {
    const context = mockServer.createTestContext('create-session');
    // Each test has isolated state
  });

  test('delete session', async ({ page }) => {
    const context = mockServer.createTestContext('delete-session');
    // Different tenant_id - no interference
  });
});
```

**How Isolation Works**:
1. Each test calls `createTestContext(testName)`
2. Unique `tenant_id` generated: `test-{testName}-{timestamp}`
3. All mock data scoped to this tenant
4. Tests can run simultaneously without conflict
5. `cleanup()` removes only this tenant's data

## Best Practices

### 1. Test Naming

```typescript
// Good: Descriptive, specific
test('displays running session with 3 activity rows', ...);

// Bad: Vague, unclear
test('test sessions', ...);
```

### 2. AAA Pattern

```typescript
test('example', async ({ page }) => {
  // ========== ARRANGE ==========
  const context = mockServer.createTestContext('example');
  await context.setSessionsState([...]);

  // ========== ACT ==========
  await page.goto('/');

  // ========== ASSERT ==========
  await expect(page.locator('.result')).toBeVisible();

  // ========== CLEANUP ==========
  await context.cleanup();
});
```

### 3. Data-Testid Selectors

```typescript
// Good: Stable, semantic
await page.locator('[data-testid="task-card"]');

// Bad: Brittle
await page.locator('.flex.rounded-lg.p-4');
```

### 4. Cleanup

```typescript
test('example', async ({ page }) => {
  const context = mockServer.createTestContext('example');
  try {
    await context.setSessionsState([...]);
    // ... test code ...
  } finally {
    await context.cleanup(); // Even if test fails
  }
});
```

## Migration from Old Tests

### Before (Global Setup)
```typescript
// global-setup.ts - pre-populates 5 sessions for ALL tests
await createSessions([...]);

// test - uses shared sessions
test('displays sessions', async ({ page }) => {
  await page.goto('/');
  // Hope the right session is there...
});
```

**Problems**: All tests share same data, can't run in parallel

### After (Isolated Contexts)
```typescript
test('displays specific session', async ({ page }) => {
  const context = mockServer.createTestContext('my-test');

  await context.setSessionsState([
    {
      id: 'specific-session',
      status: 'running',
      prompt: 'Specific test scenario',
    },
  ]);

  await page.goto(`/?${new URLSearchParams(context.getQueryParams())}`);

  await expect(page.locator('[data-testid="task-card"]'))
    .toContainText('Specific test scenario');

  await context.cleanup();
});
```

**Benefits**: Each test sets up its own data, tests can run in parallel

## Troubleshooting

### Mock Data Not Appearing

**Solutions**:
1. Verify `context.getQueryParams()` is used in page URL
2. Check mock server logs for errors
3. Ensure `await context.setSessionsState()` completes before navigation

### Parallel Test Conflicts

**Solutions**:
1. Ensure each test calls `createTestContext()` with unique name
2. Always call `context.cleanup()` after each test
3. Don't share TestContext between tests

## References

- [Mock Server Design](./Mock-Server-Design.md) - Detailed API documentation
- [E2E Test Migration Report](./E2E-Test-Migration-Report.md) - Migration analysis
- [Playwright Documentation](https://playwright.dev/docs/intro) - E2E testing framework
- [Vitest Documentation](https://vitest.dev/) - Unit testing framework
