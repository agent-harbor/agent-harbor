# How to Write Tests for WebUI

This guide covers how to write different types of tests for the Agent Harbor WebUI.

## Table of Contents

- [Test Types Overview](#test-types-overview)
- [Writing Unit Tests](#writing-unit-tests)
- [Writing Integration Tests](#writing-integration-tests)
- [Writing Scenario Tests](#writing-scenario-tests)
- [Writing E2E Tests](#writing-e2e-tests)
- [Writing Accessibility Tests](#writing-accessibility-tests)
- [Writing Performance Tests](#writing-performance-tests)
- [Common Patterns](#common-patterns)

## Test Types Overview

The WebUI testing architecture includes these layers of tests:

1. **ViewModel Unit Tests** - Test ViewModel state transitions and async operations with fake time
2. **Service Unit Tests** - Test Effect.ts services in isolation
3. **Store Unit Tests** - Test store logic with mock services
4. **Integration Tests** - Test interactions between stores and services
5. **SSR Tests** - Test server-side rendering
6. **Scenario Tests** - Test complex flows with YAML scenarios
7. **E2E Tests** - Test full application in real browser
8. **Performance Tests** - Test performance metrics and targets

## Writing Unit Tests

Unit tests verify functions, ViewModels, and isolated components without external dependencies.

### ViewModel Unit Tests

**Location**: `webui/app/src/viewmodel/__tests__/*.test.ts`

**Framework**: Vitest with Effect.ts TestClock

ViewModels can have async operations (API calls, debounced saves, etc.) that are tested
deterministically using fake time. The TestClock allows instant execution of async code
without actual delays.

**Example**: Testing async state transitions with fake time

```typescript
import { describe, it, expect, beforeEach } from 'vitest';
import { Effect } from 'effect';
import { DraftCardVM } from '../draft-card-vm';
import { TestClockImpl, resetTestTime } from '~/services/clock';

describe('DraftCardVM', () => {
  beforeEach(async () => {
    await Effect.runPromise(resetTestTime(0));
  });

  it('save status transitions through saving → saved', async () => {
    const mockApiClient = {
      saveDraft: vi.fn().mockResolvedValue({ success: true }),
    };

    const vm = new DraftCardVM({
      id: 'draft-1',
      prompt: 'Test prompt',
      apiClient: mockApiClient,
      saveDelay: 500, // 500ms debounce
    });

    // Initial state
    expect(vm.saveStatus).toBe('idle');

    // Trigger save (starts debounce timer)
    vm.updatePrompt('Updated prompt');
    expect(vm.saveStatus).toBe('unsaved');

    // Advance time past debounce
    await Effect.runPromise(TestClockImpl.advanceTime(500));

    // Should now be saving
    expect(vm.saveStatus).toBe('saving');
    expect(mockApiClient.saveDraft).toHaveBeenCalledWith('draft-1', 'Updated prompt');

    // Complete the save (resolve the promise)
    await Effect.runPromise(TestClockImpl.advanceTime(0));

    // Should now be saved
    expect(vm.saveStatus).toBe('saved');
  });

  it('handles save failures gracefully', async () => {
    const mockApiClient = {
      saveDraft: vi.fn().mockRejectedValue(new Error('Network error')),
    };

    const vm = new DraftCardVM({
      id: 'draft-1',
      prompt: 'Test prompt',
      apiClient: mockApiClient,
      saveDelay: 500,
    });

    vm.updatePrompt('Updated prompt');
    await Effect.runPromise(TestClockImpl.advanceTime(500));

    // Should show error state
    expect(vm.saveStatus).toBe('error');
    expect(vm.lastError).toBe('Network error');
  });

  it('debounces rapid edits', async () => {
    const mockApiClient = {
      saveDraft: vi.fn().mockResolvedValue({ success: true }),
    };

    const vm = new DraftCardVM({
      id: 'draft-1',
      prompt: '',
      apiClient: mockApiClient,
      saveDelay: 500,
    });

    // Rapid edits
    vm.updatePrompt('H');
    await Effect.runPromise(TestClockImpl.advanceTime(100));
    vm.updatePrompt('He');
    await Effect.runPromise(TestClockImpl.advanceTime(100));
    vm.updatePrompt('Hel');
    await Effect.runPromise(TestClockImpl.advanceTime(100));
    vm.updatePrompt('Hello');

    // Should not have saved yet (debounce resets on each edit)
    expect(mockApiClient.saveDraft).not.toHaveBeenCalled();

    // Advance past debounce from last edit
    await Effect.runPromise(TestClockImpl.advanceTime(500));

    // Should save only once with final value
    expect(mockApiClient.saveDraft).toHaveBeenCalledTimes(1);
    expect(mockApiClient.saveDraft).toHaveBeenCalledWith('draft-1', 'Hello');
  });
});
```

**Key Principles**:

- Use `resetTestTime(0)` in `beforeEach` for deterministic starting point
- Mock service dependencies (API clients, etc.) to control responses
- Use `TestClockImpl.advanceTime()` to simulate passage of time instantly
- Test all state transitions: idle → unsaved → saving → saved/error
- Test error paths by having mocks reject with errors
- Test debouncing and rate limiting with precise time control
- Tests run in <1ms regardless of actual delays in the code

### Service Unit Tests

**Location**: `webui/app/src/services/*.test.ts`

**Framework**: Vitest

**Example**: Testing the Clock service

```typescript
import { describe, it, expect } from 'vitest';
import { Effect } from 'effect';
import { Clock, LiveClock, TestClock } from './clock';

describe('Clock Service', () => {
  it('LiveClock returns real time', async () => {
    const clock = LiveClock;
    const before = Date.now();
    const now = await Effect.runPromise(clock.now);
    const after = Date.now();

    expect(now).toBeGreaterThanOrEqual(before);
    expect(now).toBeLessThanOrEqual(after);
  });

  it('TestClock advances deterministically', async () => {
    const clock = new TestClock();

    const time1 = await clock.now();
    clock.advance(1000);
    const time2 = await clock.now();

    expect(time2 - time1).toBe(1000);
  });
});
```

**Key Principles**:

- Test both Live and Test implementations
- Use `Effect.runPromise()` to execute effects
- Verify deterministic behavior for Test implementations

### Store Unit Tests

**Location**: `webui/app/src/state/__tests__/*.test.ts`

**Framework**: Vitest with mock services

**Example**: Testing LiveStore with mock services

```typescript
import { describe, it, expect, beforeEach } from 'vitest';
import { LiveStore } from '../live-store';
import { TestClock } from '../../services/clock';
import { MockApiClient } from '../../services/api-client.test';
import { MockSSEManager } from '../../services/sse-manager.test';
import { MockStorage } from '../../services/storage.test';

describe('LiveStore', () => {
  let store: LiveStore;
  let clock: TestClock;
  let apiClient: MockApiClient;

  beforeEach(() => {
    clock = new TestClock();
    apiClient = new MockApiClient();
    const sseManager = new MockSSEManager();
    const storage = new MockStorage();

    store = new LiveStore({
      clock,
      apiClient,
      sseManager,
      storage,
    });
  });

  it('initializes with sessions and drafts', async () => {
    apiClient.sessions = [{ id: 'session1', status: 'active', createdAt: '2024-01-01T00:00:00Z' }];

    await store.initialize();

    expect(store.sessions).toHaveLength(1);
    expect(store.sessions[0].id).toBe('session1');
  });

  it('updates draft with debouncing', async () => {
    const draft = store.createDraft();

    // Make multiple rapid edits
    store.updateDraftLocal(draft.id, { prompt: 'Hello' });
    store.updateDraftLocal(draft.id, { prompt: 'Hello World' });

    // Should still be unsaved
    expect(store.getDraft(draft.id)?.saveState).toBe('unsaved');

    // Advance time past debounce (500ms)
    clock.advance(600);
    await clock.flush();

    // Should now be saved
    expect(store.getDraft(draft.id)?.saveState).toBe('saved');
    expect(apiClient.savedDrafts).toContain(draft.id);
  });
});
```

**Key Principles**:

- Create fresh store and mocks in `beforeEach`
- Use TestClock for deterministic time control
- Mock all external services (API, SSE, Storage)
- Verify state changes and side effects
- Test edge cases and error conditions

### Pure Function Unit Tests

**Location**: `webui/app/src/state/__tests__/*.test.ts`

**Framework**: Vitest

**Example**: Testing activity row formatting

Events in tests have the shape the server sends: the `SessionEvent` wire
contract (`crates/ah-rest-api-contract/src/types.rs`, serialized with a
snake_case `type` tag: `thought`, `tool_use`, `tool_result`, …). A test that
builds a client-side name the server never sends proves nothing about real
sessions. Prefer replaying recorded wire events, as
`activity-feed-recordings.test.tsx` does.

```typescript
import { describe, it, expect } from 'vitest';
import { applyEventToActivity, formatActivityRow } from '../types';

describe('Activity Row Formatting', () => {
  it('formats thought event', () => {
    const activity = { rows: [] };
    const event = {
      type: 'thought',
      thought: 'Analyzing the problem...',
    };

    const updated = applyEventToActivity(activity, event);
    const formatted = formatActivityRow(updated.rows[0]);

    expect(formatted).toBe('Thoughts: Analyzing the problem...');
  });

  it('formats tool use event', () => {
    const activity = { rows: [] };
    const event = {
      type: 'tool_use',
      tool_name: 'Bash',
      tool_args: '{"command":"ls"}',
    };

    const updated = applyEventToActivity(activity, event);
    const formatted = formatActivityRow(updated.rows[0]);

    expect(formatted).toBe('Tool usage: Bash');
  });

  it('updates last_line in place without scrolling', () => {
    const activity = {
      rows: [{ type: 'tool', tool: 'Bash', lastLine: 'Running...' }],
    };
    const event = {
      type: 'tool_result',
      tool_name: 'Bash',
      tool_output: 'Complete!',
    };

    const updated = applyEventToActivity(activity, event);

    // Should update in place, not add new row
    expect(updated.rows).toHaveLength(1);
    expect(updated.rows[0].lastLine).toBe('Complete!');
  });
});
```

**Key Principles**:

- Test pure functions without external dependencies
- Cover all event types and edge cases
- Verify scrolling vs in-place update behavior
- Test state transitions comprehensively

## Writing Integration Tests

Integration tests verify interactions between stores, services, and state management.

**Location**: `webui/app/src/state/__tests__/*.test.ts`

**Framework**: Vitest with multiple mock services

**Example**: Testing SSE streaming integration

```typescript
import { describe, it, expect, beforeEach } from 'vitest';
import { LiveStore } from '../live-store';
import { TestClock } from '../../services/clock';
import { MockSSEManager } from '../../services/sse-manager.test';

describe('SSE Streaming Integration', () => {
  let store: LiveStore;
  let sseManager: MockSSEManager;

  beforeEach(() => {
    const clock = new TestClock();
    sseManager = new MockSSEManager();

    store = new LiveStore({
      clock,
      apiClient: new MockApiClient(),
      sseManager,
      storage: new MockStorage(),
    });
  });

  it('subscribes to SSE for active sessions', async () => {
    const session = {
      id: 'session1',
      status: 'active' as const,
      createdAt: '2024-01-01T00:00:00Z',
    };

    await store.addSession(session);

    // Should automatically subscribe to SSE
    expect(sseManager.subscriptions.has('session1')).toBe(true);
  });

  it('updates activity rows from SSE events', async () => {
    const session = {
      id: 'session1',
      status: 'active' as const,
      createdAt: '2024-01-01T00:00:00Z',
    };

    await store.addSession(session);

    // Emit SSE event
    sseManager.emit('session1', {
      type: 'thought',
      thought: 'Processing...',
    });

    // Activity rows should be updated
    const storedSession = store.getSession('session1');
    expect(storedSession?.activity.rows).toHaveLength(1);
    expect(storedSession?.activity.rows[0].type).toBe('thought');
  });

  it('reconnects with exponential backoff', async () => {
    const session = {
      id: 'session1',
      status: 'active' as const,
      createdAt: '2024-01-01T00:00:00Z',
    };

    await store.addSession(session);

    // Simulate disconnect
    sseManager.disconnect('session1');

    // Should attempt reconnect with backoff
    expect(sseManager.reconnectAttempts.get('session1')).toBe(1);
    expect(sseManager.backoffDelay.get('session1')).toBe(1000); // 1s

    // Simulate second disconnect
    sseManager.disconnect('session1');
    expect(sseManager.backoffDelay.get('session1')).toBe(2000); // 2s (exponential)
  });
});
```

**Key Principles**:

- Test interactions between multiple components
- Verify event propagation and state updates
- Test error handling and recovery
- Use mock services to simulate failures

## Writing Scenario Tests

Scenario tests verify complex E2E flows using YAML scenario definitions.

**Location**: `webui/app/src/test/__tests__/*.test.ts`

**Framework**: Vitest with scenario runner

**Example**: Testing task creation scenario

```typescript
import { describe, it, expect } from 'vitest';
import { loadScenario, runScenario } from '../scenario-runner';
import { TestClock } from '../../services/clock';

describe('Task Creation Scenario', () => {
  it('executes task creation happy path', async () => {
    const scenario = await loadScenario('task-creation-happy-path.yaml');
    const clock = new TestClock();

    const result = await runScenario(scenario, {
      clock,
      assertions: true,
    });

    // Verify scenario completed successfully
    expect(result.success).toBe(true);
    expect(result.failedAssertions).toHaveLength(0);

    // Verify final state
    expect(result.finalState.sessions).toHaveLength(1);
    expect(result.finalState.sessions[0].status).toBe('active');
  });

  it('handles network failures gracefully', async () => {
    const scenario = await loadScenario('draft-autosave-network-failure.yaml');
    const clock = new TestClock();

    const result = await runScenario(scenario, {
      clock,
      simulateNetworkFailures: true,
      assertions: true,
    });

    // Should complete despite network failures
    expect(result.success).toBe(true);

    // Draft should show error state
    expect(result.finalState.drafts[0].saveState).toBe('error');
    expect(result.finalState.drafts[0].lastError).toBeTruthy();
  });
});
```

**YAML Scenario Format**:

```yaml
name: Task Creation Happy Path
description: User creates a new task and it starts successfully

timeline:
  - at: 0s
    action: user_types
    target: draft_textarea
    text: 'Create a hello world program'

  - at: 0.5s
    action: user_selects
    target: model_selector
    value: 'claude-sonnet-4'

  - at: 1s
    action: user_clicks
    target: go_button

  - at: 1.5s
    event: api_response
    endpoint: POST /api/v1/tasks
    status: 200
    body:
      session_id: 'session-123'
      status: 'active'

  - at: 2s
    event: sse_event
    session_id: 'session-123'
    type: thought
    thought: "I'll create a Python hello world program"

  - at: 3s
    assertion:
      description: 'Session appears in list'
      check: sessions.length == 1

  - at: 3s
    assertion:
      description: 'Activity row shows the thought'
      check: sessions[0].activity.rows[0].type == "thought"
```

**Key Principles**:

- Define timeline with precise timing
- Include API responses and SSE events
- Add assertions at key points
- Test both happy path and error scenarios
- Use deterministic time (TestClock)

## Writing E2E Tests

E2E tests verify full application behavior in a real browser.

**Location**: `webui/e2e-tests/tests/*.spec.ts`

**Framework**: Playwright

**Example**: Testing task creation flow

```typescript
import { test, expect } from '@playwright/test';
import { setupLogging } from '../test-helpers/logging';

test.describe('Task Creation Flow', () => {
  test.beforeEach(async ({ page }, testInfo) => {
    setupLogging(page, testInfo);
    await page.goto('/');
  });

  test('creates task successfully', async ({ page }) => {
    // Fill in draft
    await page.fill('[data-testid="draft-textarea"]', 'Create a hello world program');

    // Select model
    await page.click('[data-testid="model-selector"]');
    await page.click('text=Claude Sonnet 4');

    // Submit
    await page.click('[data-testid="go-button"]');

    // Wait for session to appear
    await expect(page.locator('[data-testid="session-card"]')).toBeVisible({
      timeout: 5000,
    });

    // Verify session details
    const sessionCard = page.locator('[data-testid="session-card"]').first();
    await expect(sessionCard).toContainText('Active');

    // Verify activity rows appear
    const activityRows = sessionCard.locator('[data-testid="activity-row"]');
    await expect(activityRows).toHaveCount(1, { timeout: 3000 });
  });

  test('shows save indicator during autosave', async ({ page }) => {
    const textarea = page.locator('[data-testid="draft-textarea"]');
    const saveIndicator = page.locator('[data-testid="save-indicator"]');

    // Type in textarea
    await textarea.fill('Hello');

    // Should show "unsaved"
    await expect(saveIndicator).toContainText('Unsaved');

    // Wait for debounce + save
    await page.waitForTimeout(600);

    // Should show "saved"
    await expect(saveIndicator).toContainText('Saved');
  });

  test('handles API errors with toast', async ({ page }) => {
    // Mock API to return error
    await page.route('**/api/v1/tasks', route => {
      route.fulfill({
        status: 500,
        body: JSON.stringify({ error: 'Internal server error' }),
      });
    });

    // Try to create task
    await page.fill('[data-testid="draft-textarea"]', 'Test prompt');
    await page.click('[data-testid="go-button"]');

    // Should show error toast
    const toast = page.locator('[data-testid="toast"]');
    await expect(toast).toBeVisible();
    await expect(toast).toContainText('Failed to create task');
  });
});
```

**Key Principles**:

- Use `data-testid` attributes for stable selectors
- Use `setupLogging()` for comprehensive debugging
- Wait for async operations with proper timeouts
- Mock API responses for error testing
- Verify visual feedback (loading states, toasts)
- Test keyboard navigation alongside mouse clicks

## Writing Accessibility Tests

Accessibility tests verify WCAG AA compliance and keyboard navigation.

**Location**: `webui/e2e-tests/tests/accessibility.spec.ts`

**Framework**: Playwright with axe-core

**Example**: Testing accessibility compliance

```typescript
import { test, expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';

test.describe('Accessibility', () => {
  test('task feed has no accessibility violations', async ({ page }) => {
    await page.goto('/');

    const accessibilityScanResults = await new AxeBuilder({ page })
      .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa'])
      .analyze();

    expect(accessibilityScanResults.violations).toEqual([]);
  });

  test('keyboard navigation works', async ({ page }) => {
    await page.goto('/');

    // Focus should start on first draft card
    await page.keyboard.press('Tab');
    const firstCard = page.locator('[data-testid="draft-card"]').first();
    await expect(firstCard).toBeFocused();

    // Arrow down to select next card
    await page.keyboard.press('ArrowDown');
    const secondCard = page.locator('[data-testid="session-card"]').first();
    await expect(secondCard).toHaveClass(/selected/);

    // Enter to open details
    await page.keyboard.press('Enter');
    await expect(page).toHaveURL(/\/sessions\//);
  });

  test('screen reader announcements for status updates', async ({ page }) => {
    await page.goto('/');

    // Check for aria-live region
    const liveRegion = page.locator('[aria-live="polite"]');
    await expect(liveRegion).toBeAttached();

    // Create task (triggers status update)
    await page.fill('[data-testid="draft-textarea"]', 'Test');
    await page.click('[data-testid="go-button"]');

    // Live region should announce status change
    await expect(liveRegion).toContainText('Task created successfully');
  });

  test('high contrast mode', async ({ page, context }) => {
    // Enable high contrast mode
    await context.emulateMedia({ forcedColors: 'active' });
    await page.goto('/');

    // Verify focus indicators are still visible
    await page.keyboard.press('Tab');
    const focused = page.locator(':focus');
    await expect(focused).toHaveCSS('outline-width', '2px');
  });
});
```

**Key Principles**:

- Use axe-core for automated WCAG checks
- Test keyboard-only navigation
- Verify ARIA attributes and live regions
- Test focus management
- Check high contrast mode support
- Test screen reader compatibility

## Writing Performance Tests

Performance tests verify metrics and performance targets.

**Location**: `webui/e2e-tests/tests/performance-tests.spec.ts`

**Framework**: Playwright with Chrome DevTools Protocol

**Example**: Testing performance metrics

```typescript
import { test, expect } from '@playwright/test';

test.describe('Performance', () => {
  test('TTI under 2s on 3G Fast', async ({ page, context }) => {
    // Enable network throttling
    const client = await context.newCDPSession(page);
    await client.send('Network.emulateNetworkConditions', {
      offline: false,
      downloadThroughput: (1.6 * 1024 * 1024) / 8, // 1.6 Mbps
      uploadThroughput: (750 * 1024) / 8, // 750 Kbps
      latency: 150, // 150ms RTT
    });

    // TTI: elapsed time from navigation start until the page accepts input.
    // performance.now() counts from the navigation's time origin, so the value
    // read once the draft box has taken a keystroke is that interval.
    await page.goto('/');
    await page.locator('[data-testid="draft-textarea"]').fill('x');
    const tti = await page.evaluate(() => performance.now());

    expect(tti).toBeLessThan(2000); // < 2s
  });

  test('SSE latency under 300ms', async ({ page }) => {
    // Record when the browser receives each SSE message, before the app sees it
    await page.addInitScript(() => {
      const received = ((window as any).__sseReceived = new Map<string, number>());
      const Original = window.EventSource;
      window.EventSource = class extends Original {
        constructor(url: string | URL, init?: EventSourceInit) {
          super(url, init);
          this.addEventListener('message', e => {
            const marker = /latency-marker-\d+/.exec((e as MessageEvent).data)?.[0];
            if (marker && !received.has(marker)) received.set(marker, performance.now());
          });
        }
      };
    });
    await page.goto(`/tasks/${sessionId}`);

    // Wait for the row that carries this event's marker, timed on the same clock
    const marker = `latency-marker-${Date.now()}`;
    const rendered = page.evaluate(
      m =>
        new Promise<number>(resolve => {
          const observer = new MutationObserver(() => {
            if (document.body.innerText.includes(m)) {
              observer.disconnect();
              resolve(performance.now());
            }
          });
          observer.observe(document.body, { childList: true, subtree: true, characterData: true });
        }),
      marker,
    );
    await mock.pushEvents(sessionId, [{ type: 'thought', thought: marker }]);
    const renderedAt = await rendered;
    const receivedAt = await page.evaluate(m => (window as any).__sseReceived.get(m), marker);

    expect(receivedAt).toBeDefined(); // the event came over SSE, not some other path
    expect(renderedAt - receivedAt).toBeLessThan(300); // receipt to rendered row < 300ms
  });

  test('memory usage stable during SSE streaming', async ({ page, context }) => {
    await page.goto(`/tasks/${sessionId}`);
    const client = await context.newCDPSession(page);
    const heapMB = async () => {
      await client.send('HeapProfiler.collectGarbage');
      const { metrics } = await client.send('Performance.getMetrics');
      return metrics.find(m => m.name === 'JSHeapUsedSize')!.value / 1024 / 1024;
    };
    await client.send('Performance.enable');

    const before = await heapMB();

    // A stated workload: 1,000 events, all of which must render
    const events = Array.from({ length: 1000 }, (_, i) => ({
      type: 'thought',
      thought: `stream-load ${i}`,
    }));
    await mock.pushEvents(sessionId, events);
    await expect(page.getByText('stream-load 999')).toBeVisible();

    // Leave the page so its stream is torn down, then measure what remains
    await page.goto('/');
    const after = await heapMB();

    expect(after - before).toBeLessThan(10); // < 10 MB retained
  });
});
```

In these examples `mock` is the suite's mock-server `TestContext`
(`webui/e2e-tests/test-helpers/mock-server.ts`) and `sessionId` a session it
seeded. Each measurement is the interval its name claims: navigation start to
input accepted, SSE receipt of one identified event to its rendered row, and
memory retained after a known number of events and the stream's teardown.

**Key Principles**:

- Use Chrome DevTools Protocol for detailed metrics
- Simulate realistic network conditions
- Measure Core Web Vitals (FCP, LCP, TTI, CLS)
- Test memory usage and leaks
- Verify performance budgets

## Common Patterns

### Test Isolation

Always ensure tests are independent:

```typescript
describe('MyComponent', () => {
  beforeEach(() => {
    // Reset all state before each test
    store.reset();
    mockApi.reset();
    clock.reset();
  });

  afterEach(() => {
    // Clean up any subscriptions/timers
    store.cleanup();
  });
});
```

### Async Testing

Use proper async/await patterns:

```typescript
// Good: Wait for async operations
test('saves draft', async () => {
  await store.updateDraftLocal('draft1', { prompt: 'Hello' });
  clock.advance(600);
  await clock.flush(); // Wait for pending promises

  expect(store.getDraft('draft1')?.saveState).toBe('saved');
});

// Bad: Not waiting for async operations
test('saves draft', () => {
  store.updateDraftLocal('draft1', { prompt: 'Hello' });
  clock.advance(600);
  // Missing await - test will be flaky
  expect(store.getDraft('draft1')?.saveState).toBe('saved');
});
```

### Meaningful Assertions

Write descriptive assertions:

```typescript
// Good: Clear what we're testing
expect(store.sessions).toHaveLength(1);
expect(store.sessions[0].id).toBe('session-123');
expect(store.sessions[0].status).toBe('active');

// Bad: Vague assertions
expect(store.sessions.length > 0).toBe(true);
expect(store.sessions[0]).toBeTruthy();
```

### Testing Error Conditions

Always test error paths:

```typescript
test('handles API errors gracefully', async () => {
  mockApi.nextError = new Error('Network failure');

  await expect(store.createTask('Test prompt')).rejects.toThrow('Network failure');

  // Should show error state
  expect(store.lastError).toBe('Network failure');

  // Should show toast
  expect(store.toasts).toHaveLength(1);
  expect(store.toasts[0].type).toBe('error');
});
```

### Using Test Data Builders

Create reusable test data:

```typescript
// Test data builder
function createMockSession(overrides = {}) {
  return {
    id: 'session-' + Math.random(),
    status: 'active' as const,
    createdAt: new Date().toISOString(),
    prompt: 'Test prompt',
    ...overrides,
  };
}

// Usage
test('sorts sessions by date', () => {
  const older = createMockSession({ createdAt: '2024-01-01T00:00:00Z' });
  const newer = createMockSession({ createdAt: '2024-01-02T00:00:00Z' });

  store.addSession(older);
  store.addSession(newer);

  expect(store.sessions[0].id).toBe(newer.id);
});
```

## Next Steps

- Read [How to Run Tests](./How-To-Run-Tests.md) for execution instructions
- Read [Troubleshooting Guide](./Troubleshooting-Guide.md) when tests fail
- Read [Best Practices](./Best-Practices.md) for maintaining test quality
