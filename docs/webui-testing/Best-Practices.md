# WebUI Testing Best Practices

This guide documents best practices for writing and maintaining high-quality tests.

## Table of Contents

- [Test Design Principles](#test-design-principles)
- [Test Structure](#test-structure)
- [Naming Conventions](#naming-conventions)
- [Mock Services](#mock-services)
- [Time Control](#time-control)
- [Assertions](#assertions)
- [Test Data](#test-data)
- [Error Handling](#error-handling)
- [Performance](#performance)
- [Maintenance](#maintenance)
- [Team Practices](#team-practices)

## Test Design Principles

### 1. Test One Thing at a Time

Each test should verify a single behavior or requirement.

```typescript
// Bad: Testing multiple things
test('draft workflow', async () => {
  store.createDraft();
  expect(store.drafts).toHaveLength(1);

  store.updateDraftLocal('draft1', { prompt: 'Hello' });
  expect(store.getDraft('draft1')?.prompt).toBe('Hello');

  clock.advance(600);
  expect(store.getDraft('draft1')?.saveState).toBe('saved');

  store.submitDraft('draft1');
  expect(store.sessions).toHaveLength(1);
});

// Good: Separate tests
test('creates draft', () => {
  store.createDraft();
  expect(store.drafts).toHaveLength(1);
});

test('updates draft locally', () => {
  store.createDraft();
  store.updateDraftLocal('draft1', { prompt: 'Hello' });
  expect(store.getDraft('draft1')?.prompt).toBe('Hello');
});

test('autosaves draft after debounce', async () => {
  store.createDraft();
  store.updateDraftLocal('draft1', { prompt: 'Hello' });

  clock.advance(600);
  await clock.flush();

  expect(store.getDraft('draft1')?.saveState).toBe('saved');
});
```

**Why**: Single-responsibility tests are easier to understand, debug, and maintain.

### 2. Test Behavior, Not Implementation

Focus on what the code does, not how it does it.

```typescript
// Bad: Testing implementation details
test('uses debounce timer', () => {
  store.updateDraftLocal('draft1', { prompt: 'Hello' });
  expect(store._internalDebounceTimer).toBeDefined(); // ❌ Internal detail
});

// Good: Testing behavior
test('saves draft after 500ms of inactivity', async () => {
  store.updateDraftLocal('draft1', { prompt: 'Hello' });

  // Still unsaved immediately
  expect(store.getDraft('draft1')?.saveState).toBe('unsaved');

  // Saved after debounce
  clock.advance(600);
  await clock.flush();
  expect(store.getDraft('draft1')?.saveState).toBe('saved');
});
```

**Why**: Implementation can change, but behavior should remain stable.

### 3. Make Tests Independent

Each test should be able to run in isolation.

```typescript
// Bad: Tests depend on execution order
let testStore: LiveStore;

test('test 1', () => {
  testStore = new LiveStore(services);
  testStore.addSession({ id: 'session1' });
});

test('test 2', () => {
  // ❌ Assumes session1 exists from test 1
  expect(testStore.sessions).toHaveLength(1);
});

// Good: Each test is independent
describe('LiveStore', () => {
  let store: LiveStore;

  beforeEach(() => {
    store = new LiveStore(createMockServices());
  });

  test('test 1', () => {
    store.addSession({ id: 'session1' });
    expect(store.sessions).toHaveLength(1);
  });

  test('test 2', () => {
    // ✓ Each test gets fresh store
    expect(store.sessions).toHaveLength(0);
  });
});
```

**Why**: Independent tests can run in any order and in parallel.

### 4. Use Deterministic Inputs

Avoid random or time-dependent test data.

```typescript
// Bad: Non-deterministic
test('sorts sessions by date', () => {
  const session1 = { id: uuid(), createdAt: new Date().toISOString() };
  const session2 = { id: uuid(), createdAt: new Date().toISOString() };
  // ❌ May randomly fail due to same timestamp
});

// Good: Deterministic
test('sorts sessions by date', () => {
  const older = { id: 'session1', createdAt: '2024-01-01T00:00:00Z' };
  const newer = { id: 'session2', createdAt: '2024-01-02T00:00:00Z' };

  store.addSession(older);
  store.addSession(newer);

  expect(store.sessions[0].id).toBe('session2'); // Newest first
});
```

**Why**: Deterministic tests are reliable and reproducible.

### 5. Test Edge Cases

Don't just test the happy path.

```typescript
describe('draft autosave', () => {
  test('saves successfully (happy path)', async () => {
    store.updateDraftLocal('draft1', { prompt: 'Hello' });
    clock.advance(600);
    await clock.flush();
    expect(store.getDraft('draft1')?.saveState).toBe('saved');
  });

  test('handles network errors', async () => {
    mockApi.nextError = new Error('Network failure');
    store.updateDraftLocal('draft1', { prompt: 'Hello' });
    clock.advance(600);
    await clock.flush();
    expect(store.getDraft('draft1')?.saveState).toBe('error');
    expect(store.getDraft('draft1')?.lastError).toBeTruthy();
  });

  test('coalesces edits made inside the debounce window', async () => {
    store.updateDraftLocal('draft1', { prompt: 'Hello' });
    clock.advance(300); // Halfway through debounce: no request sent yet
    store.updateDraftLocal('draft1', { prompt: 'Hello World' });
    clock.advance(300); // The first debounce was restarted, so nothing fires
    await clock.flush();

    // Only one save call with latest text
    expect(mockApi.savedDrafts.get('draft1')).toBe('Hello World');
  });

  test('handles empty prompt', async () => {
    store.updateDraftLocal('draft1', { prompt: '' });
    clock.advance(600);
    await clock.flush();
    expect(store.getDraft('draft1')?.saveState).toBe('saved');
  });

  test('handles very long prompt', async () => {
    const longPrompt = 'a'.repeat(10000);
    store.updateDraftLocal('draft1', { prompt: longPrompt });
    clock.advance(600);
    await clock.flush();
    expect(store.getDraft('draft1')?.saveState).toBe('saved');
  });
});
```

**Why**: Edge cases often expose bugs that happy path tests miss.

## Test Structure

### AAA Pattern (Arrange, Act, Assert)

Structure tests clearly:

```typescript
test('updates draft local state', () => {
  // Arrange: Set up test data and dependencies
  const draft = store.createDraft();
  const updates = { prompt: 'Hello World' };

  // Act: Perform the action being tested
  store.updateDraftLocal(draft.id, updates);

  // Assert: Verify the expected outcome
  const updated = store.getDraft(draft.id);
  expect(updated?.prompt).toBe('Hello World');
  expect(updated?.saveState).toBe('unsaved');
});
```

### Given-When-Then (BDD Style)

For more complex scenarios:

```typescript
test('draft autosave ignores the reply of a save the user overtook', async () => {
  // Given: A save of 'Initial' is in flight and its reply is held back
  const draft = store.createDraft();
  let resolveFirstSave!: (saved: Draft) => void;
  mockApi.updateDraft.mockReturnValueOnce(new Promise(resolve => (resolveFirstSave = resolve)));
  store.updateDraftLocal(draft.id, { prompt: 'Initial' });
  clock.advance(500); // The debounce fires: the request is sent
  expect(store.getDraft(draft.id)?.saveState).toBe('saving');

  // When: The user edits, and only then the first reply arrives
  store.updateDraftLocal(draft.id, { prompt: 'Updated' });
  resolveFirstSave({ ...draft, prompt: 'Initial' });
  await clock.flush();

  // Then: The stale reply does not mark the newer text saved
  expect(store.getDraft(draft.id)?.saveState).toBe('unsaved');
  expect(store.getDraft(draft.id)?.prompt).toBe('Updated');

  // And: The newer text is saved by its own request
  mockApi.updateDraft.mockResolvedValueOnce({ ...draft, prompt: 'Updated' });
  clock.advance(500);
  await clock.flush();
  expect(mockApi.updateDraft).toHaveBeenLastCalledWith(draft.id, { prompt: 'Updated' });
  expect(store.getDraft(draft.id)?.saveState).toBe('saved');
});
```

### Describe Blocks for Organization

```typescript
describe('LiveStore', () => {
  describe('session management', () => {
    test('lists sessions sorted by date', () => {
      /* ... */
    });
    test('adds new session', () => {
      /* ... */
    });
    test('removes session', () => {
      /* ... */
    });
  });

  describe('draft management', () => {
    test('creates new draft', () => {
      /* ... */
    });
    test('updates draft locally', () => {
      /* ... */
    });
    test('submits draft', () => {
      /* ... */
    });
  });

  describe('SSE subscription', () => {
    test('subscribes for active sessions', () => {
      /* ... */
    });
    test('unsubscribes on session complete', () => {
      /* ... */
    });
    test('reconnects on disconnect', () => {
      /* ... */
    });
  });
});
```

## Naming Conventions

### Test Names

Use descriptive names that explain what is being tested:

```typescript
// Bad: Vague names
test('test1', () => {
  /* ... */
});
test('it works', () => {
  /* ... */
});
test('draft', () => {
  /* ... */
});

// Good: Descriptive names
test('creates draft with default values', () => {
  /* ... */
});
test('updates draft local state immediately', () => {
  /* ... */
});
test('saves draft after 500ms debounce', () => {
  /* ... */
});
test('invalidates in-flight save on new edit', () => {
  /* ... */
});
```

### Test File Names

Follow consistent naming:

```
component-name.test.ts        # Unit tests
feature-name.test.ts          # Integration tests
feature-name.spec.ts          # E2E tests
```

Examples:

- `clock.test.ts` - Clock service unit tests
- `draft-autosave-comprehensive.test.ts` - Draft autosave integration tests
- `task-creation-flow.spec.ts` - Task creation E2E tests

### Variable Names

Use clear, descriptive names:

```typescript
// Bad: Unclear names
const s = store.createSession();
const d = store.getDraft('1');
const t = Date.now();

// Good: Clear names
const session = store.createSession();
const draft = store.getDraft('draft1');
const timestamp = await clock.now();
```

## Mock Services

### Always Use Mocks in Unit Tests

Never make real network calls or use real time:

```typescript
// Bad: Real dependencies
test('fetches sessions', async () => {
  const response = await fetch('http://localhost:3001/api/v1/sessions');
  // ❌ Requires real server
});

// Good: Mock dependencies
test('fetches sessions', async () => {
  mockApi.sessions = [{ id: 'session1' }];
  const sessions = await store.listSessions();
  expect(sessions).toHaveLength(1);
});
```

### Create Reusable Mock Factories

```typescript
// mock-factories.ts
export function createMockClock(): TestClock {
  return new TestClock();
}

export function createMockApiClient(overrides = {}): MockApiClient {
  const client = new MockApiClient();
  Object.assign(client, overrides);
  return client;
}

export function createMockServices(overrides = {}) {
  return {
    clock: createMockClock(),
    apiClient: createMockApiClient(),
    sseManager: new MockSSEManager(),
    storage: new MockStorage(),
    ...overrides,
  };
}

// Usage in tests
test('my test', () => {
  const services = createMockServices({
    apiClient: createMockApiClient({ sessions: [mockSession] }),
  });
  const store = new LiveStore(services);
  // ...
});
```

### Verify Mock Interactions

```typescript
test('calls API with correct parameters', async () => {
  const mockApi = createMockApiClient();
  const store = new LiveStore({ apiClient: mockApi, ...otherServices });

  await store.createTask({
    prompt: 'Test prompt',
    model: 'claude-sonnet-4',
  });

  // Verify mock was called correctly
  expect(mockApi.createTaskCalled).toBe(true);
  expect(mockApi.lastCreateTaskParams).toEqual({
    prompt: 'Test prompt',
    model: 'claude-sonnet-4',
  });
});
```

## Time Control

### Always Use TestClock in Unit Tests

```typescript
// Bad: Real time
test('debounces saves', async () => {
  store.updateDraftLocal('draft1', { prompt: 'Hello' });
  await new Promise(resolve => setTimeout(resolve, 600));
  // ❌ Slow, non-deterministic
});

// Good: TestClock
test('debounces saves', async () => {
  store.updateDraftLocal('draft1', { prompt: 'Hello' });
  clock.advance(600);
  await clock.flush();
  // ✓ Fast, deterministic
});
```

### Advance Time Explicitly

```typescript
test('retries with exponential backoff', async () => {
  // Initial connection fails
  mockApi.nextError = new Error('Connection failed');
  await store.connectSSE('session1');

  // First retry after 1s
  clock.advance(1000);
  await clock.flush();
  expect(mockApi.connectAttempts).toBe(2);

  // Second retry after 2s (exponential backoff)
  clock.advance(2000);
  await clock.flush();
  expect(mockApi.connectAttempts).toBe(3);

  // Third retry after 4s
  clock.advance(4000);
  await clock.flush();
  expect(mockApi.connectAttempts).toBe(4);
});
```

### Wait for Async Operations

```typescript
test('processes async operations', async () => {
  store.updateDraftLocal('draft1', { prompt: 'Hello' });

  clock.advance(600);
  await clock.flush(); // ✓ Wait for pending promises

  expect(store.getDraft('draft1')?.saveState).toBe('saved');
});
```

## Assertions

### Use Specific Assertions

```typescript
// Bad: Generic assertions
expect(store.sessions.length > 0).toBe(true);
expect(!!store.getDraft('draft1')).toBe(true);

// Good: Specific assertions
expect(store.sessions).toHaveLength(1);
expect(store.getDraft('draft1')).toBeDefined();
expect(store.getDraft('draft1')?.prompt).toBe('Hello');
```

### Assert All Expected Changes

```typescript
// Bad: Partial verification
test('updates draft', () => {
  store.updateDraftLocal('draft1', { prompt: 'Hello' });
  expect(store.getDraft('draft1')?.prompt).toBe('Hello');
  // ❌ Missing other assertions
});

// Good: Complete verification
test('updates draft', async () => {
  const before = await clock.now();

  store.updateDraftLocal('draft1', { prompt: 'Hello' });

  const draft = store.getDraft('draft1');
  expect(draft?.prompt).toBe('Hello');
  expect(draft?.saveState).toBe('unsaved');
  expect(draft?.updatedAt).toBeGreaterThanOrEqual(before);
});
```

### Use Descriptive Error Messages

```typescript
// Bad: No context
expect(sessions).toHaveLength(1);

// Good: Helpful message
expect(sessions).toHaveLength(1, 'Should have exactly one session after creation');

// Good: Custom matcher with message
await expect(page.locator('[data-testid="session-card"]')).toBeVisible({
  timeout: 5000,
  message: 'Session card should appear after task creation',
});
```

### Assert Error Conditions

```typescript
test('throws error on invalid input', () => {
  expect(() => {
    store.updateDraftLocal('', { prompt: 'Hello' });
  }).toThrow('Draft ID cannot be empty');
});

test('handles API errors', async () => {
  mockApi.nextError = new Error('Network failure');

  await expect(store.createTask('Test')).rejects.toThrow('Network failure');

  expect(store.lastError).toBe('Network failure');
});
```

## Test Data

### Use Test Data Builders

```typescript
// test-builders.ts
export function buildMockSession(overrides = {}) {
  return {
    id: 'session-' + Math.random().toString(36).substr(2, 9),
    status: 'active' as const,
    createdAt: '2024-01-01T00:00:00Z',
    prompt: 'Test prompt',
    model: 'claude-sonnet-4',
    activity: { rows: [] },
    ...overrides,
  };
}

export function buildMockDraft(overrides = {}) {
  return {
    id: 'draft-' + Math.random().toString(36).substr(2, 9),
    prompt: '',
    model: 'claude-sonnet-4',
    saveState: 'unsaved' as const,
    createdAt: '2024-01-01T00:00:00Z',
    updatedAt: '2024-01-01T00:00:00Z',
    ...overrides,
  };
}

// Usage
test('sorts sessions by date', () => {
  const older = buildMockSession({ createdAt: '2024-01-01T00:00:00Z' });
  const newer = buildMockSession({ createdAt: '2024-01-02T00:00:00Z' });

  store.addSession(older);
  store.addSession(newer);

  expect(store.sessions[0].id).toBe(newer.id);
});
```

### Avoid Magic Numbers

```typescript
// Bad: Magic numbers
test('debounces saves', async () => {
  store.updateDraftLocal('draft1', { prompt: 'Hello' });
  clock.advance(500); // ❌ What does 500 mean?
});

// Good: Named constants
const DRAFT_AUTOSAVE_DEBOUNCE_MS = 500;

test('debounces saves', async () => {
  store.updateDraftLocal('draft1', { prompt: 'Hello' });
  clock.advance(DRAFT_AUTOSAVE_DEBOUNCE_MS + 100); // ✓ Clear intent
});
```

### Use Realistic Test Data

```typescript
// Bad: Unrealistic data
const session = {
  id: '1',
  prompt: 'a',
  createdAt: '2000-01-01T00:00:00Z',
};

// Good: Realistic data
const session = {
  id: 'session-abc123',
  prompt: 'Create a Python hello world program',
  createdAt: '2024-01-15T14:30:00Z',
};
```

## Error Handling

### Test Both Success and Failure Paths

```typescript
describe('createTask', () => {
  test('creates task successfully', async () => {
    mockApi.createTaskResponse = { session_id: 'session1' };

    const result = await store.createTask('Test');

    expect(result.sessionId).toBe('session1');
    expect(store.sessions).toHaveLength(1);
  });

  test('handles API error', async () => {
    mockApi.nextError = new Error('API error');

    await expect(store.createTask('Test')).rejects.toThrow('API error');

    expect(store.sessions).toHaveLength(0);
    expect(store.lastError).toBe('API error');
  });

  test('shows error toast', async () => {
    mockApi.nextError = new Error('API error');

    await expect(store.createTask('Test')).rejects.toThrow();

    expect(store.toasts).toHaveLength(1);
    expect(store.toasts[0].type).toBe('error');
  });
});
```

### Test Error Recovery

```typescript
test('recovers from temporary errors', async () => {
  // First attempt fails
  mockApi.nextError = new Error('Temporary error');
  await expect(store.saveDraft('draft1')).rejects.toThrow();

  // Second attempt succeeds
  mockApi.nextError = null;
  await store.saveDraft('draft1');

  expect(store.getDraft('draft1')?.saveState).toBe('saved');
  expect(store.getDraft('draft1')?.lastError).toBeNull();
});
```

## Performance

### Keep Tests Fast

```typescript
// Bad: Unnecessary delays
test('saves draft', async () => {
  store.updateDraftLocal('draft1', { prompt: 'Hello' });
  await new Promise(resolve => setTimeout(resolve, 1000)); // ❌ Slow
});

// Good: Use TestClock
test('saves draft', async () => {
  store.updateDraftLocal('draft1', { prompt: 'Hello' });
  clock.advance(600); // ✓ Instant
  await clock.flush();
});
```

### Run Tests in Parallel

```typescript
// For independent tests
test.concurrent('test 1', async () => {
  // ...
});

test.concurrent('test 2', async () => {
  // ...
});

// Or configure project for parallel execution
export default defineConfig({
  test: {
    pool: 'threads',
    poolOptions: {
      threads: {
        maxThreads: 8,
      },
    },
  },
});
```

### Mark Slow Tests

```typescript
// Skip slow tests in development
test.skip('slow integration test', async () => {
  // Only run in CI
});

// Or mark as slow
test('slow test', { timeout: 60000 }, async () => {
  // Test code
});
```

## Maintenance

### Keep Tests DRY

Extract common setup:

```typescript
// Bad: Repeated setup
describe('LiveStore', () => {
  test('test 1', () => {
    const clock = new TestClock();
    const apiClient = new MockApiClient();
    const store = new LiveStore({ clock, apiClient, ...services });
    // Test code
  });

  test('test 2', () => {
    const clock = new TestClock();
    const apiClient = new MockApiClient();
    const store = new LiveStore({ clock, apiClient, ...services });
    // Test code
  });
});

// Good: Shared setup
describe('LiveStore', () => {
  let store: LiveStore;
  let clock: TestClock;
  let apiClient: MockApiClient;

  beforeEach(() => {
    clock = new TestClock();
    apiClient = new MockApiClient();
    store = new LiveStore({ clock, apiClient, ...services });
  });

  test('test 1', () => {
    // Test code
  });

  test('test 2', () => {
    // Test code
  });
});
```

### Document Complex Tests

```typescript
test('coalesces edits made within the debounce window', async () => {
  /**
   * This tests the debounce, before any request is in flight:
   * 1. User types "Hello" → starts 500ms debounce
   * 2. After 300ms, types more → the first save never fires
   * 3. New 500ms debounce starts
   * 4. Only final content "Hello World" should be saved
   *
   * Bug fixed: Previously both saves would fire, causing
   * server state inconsistency.
   */
  store.updateDraftLocal('draft1', { prompt: 'Hello' });
  clock.advance(300);
  store.updateDraftLocal('draft1', { prompt: 'Hello World' });
  clock.advance(600);
  await clock.flush();

  expect(mockApi.saveCallCount).toBe(1);
  expect(mockApi.savedDrafts.get('draft1')).toBe('Hello World');
});
```

### Update Tests with Code

When modifying code, update tests immediately:

```typescript
// Before: Feature only supported single model
test('creates task with model', async () => {
  await store.createTask('Test', { model: 'claude-sonnet-4' });
  expect(store.sessions[0].model).toBe('claude-sonnet-4');
});

// After: Feature now supports multiple models
test('creates task with multiple models', async () => {
  await store.createTask('Test', {
    models: ['claude-sonnet-4', 'gpt-4'],
  });
  expect(store.sessions[0].models).toEqual(['claude-sonnet-4', 'gpt-4']);
});
```

## Team Practices

### Code Review Checklist

When reviewing tests:

- [ ] Tests are independent and isolated
- [ ] Uses mock services (no real HTTP/time)
- [ ] Uses TestClock for time control
- [ ] Clear test names describing what is tested
- [ ] Tests both success and error paths
- [ ] Appropriate assertions (not too few, not too many)
- [ ] Tests pass consistently (run 10+ times)
- [ ] Fast execution (<1s per test preferred)

### Continuous Improvement

```bash
# Run tests frequently
just webui-test-unit

# Check coverage
cd webui/app && yarn test:coverage

# Monitor test execution time
just webui-test-all --reporter=json > results.json

# Look for slow tests
grep '"duration"' results.json | sort -n | tail -10
```

### Document Patterns

Create team documentation for common patterns:

```typescript
/**
 * Standard pattern for testing draft autosave:
 *
 * 1. Update draft locally
 * 2. Verify immediate state (unsaved)
 * 3. Advance TestClock past debounce (500ms + buffer)
 * 4. Flush pending promises
 * 5. Verify final state (saved)
 */
test('example autosave test', async () => {
  store.updateDraftLocal('draft1', { prompt: 'Hello' });
  expect(store.getDraft('draft1')?.saveState).toBe('unsaved');

  clock.advance(600);
  await clock.flush();

  expect(store.getDraft('draft1')?.saveState).toBe('saved');
});
```

## Summary

Key principles for high-quality tests:

1. **Test behavior, not implementation**
2. **Keep tests independent and isolated**
3. **Use deterministic inputs and mocks**
4. **Control time with TestClock**
5. **Write clear, descriptive test names**
6. **Test both success and error paths**
7. **Keep tests fast with parallel execution**
8. **Maintain tests alongside code**

Following these practices ensures:

- Reliable tests (zero flakiness)
- Fast feedback (<10s for unit tests)
- Easy debugging (clear failures)
- Maintainable test suite (scales to 300+ tests)

## Additional Resources

- [WebUI Testing Architecture](../../specs/WebUI-Testing-Architecture.md)
- [How to Write Tests](./How-To-Write-Tests.md)
- [How to Run Tests](./How-To-Run-Tests.md)
- [Troubleshooting Guide](./Troubleshooting-Guide.md)
