# Testing Architecture for Agent-Developed Software

## The Testing Pyramid for Agents

Agents benefit from a modified testing pyramid that emphasizes integration:

```
    /\     E2E Tests (few — browser/system-level only)
   /--\
  /----\   Integration Tests (MANY — real components, real DB, real HTTP)
 /------\
/--------\ Unit Tests (pure logic, state machines, data transforms)
```

The key difference from the traditional pyramid: the integration layer is
deliberately THICK. Agents can spin up real databases and real HTTP servers
cheaply. Use that advantage.

## ViewModel/View Separation

Separate business logic from rendering in any UI code:

- **ViewModel**: Pure state + transitions, testable without a browser or display
- **View**: Thin renderer that maps VM state to UI output
- **Stories/Snapshots**: Visual verification from hardcoded VM state

This pattern works for any UI framework (React, SolidJS, terminal UIs, native).

Benefits for agent development:

- ViewModel tests run in milliseconds, enabling fast iteration
- View bugs are isolated to rendering, not logic
- Stories provide visual regression coverage without fragile selectors

## Mock Only What You Can't Control

A mock is justified ONLY when the real component is:

1. **Non-deterministic** — LLM responses, random generators, system clock
2. **Expensive** — paid API calls, rate-limited services
3. **Unavailable** — external webhooks, third-party services you don't own

Everything else should be real:

- Your database: use a test instance or in-memory variant
- Your HTTP server: spin up the real server on a random port
- Your file system: use temp directories
- Your message queues: use embedded/in-process brokers

When you DO mock, document it inline:

```
// Mock: LLM provider (non-deterministic, $0.01/call)
let mock_llm = MockLlmProvider::new().with_response("fixed response");
```

## Scenario-Driven Testing

Define test scenarios as data (YAML, JSON, or inline structs) that describe:

1. Initial state
2. Sequence of actions/events
3. Expected state after each step

This enables:

- Same scenarios run across multiple test layers (unit, integration, E2E)
- Easy to add new test cases without writing new test code
- Agents can generate scenarios directly from requirements
- Scenarios serve as living documentation of behavior

Example pattern:

```
scenario: "user creates and completes a task"
steps:
  - action: create_task(title: "Buy groceries")
    expect: task_count == 1, status == "pending"
  - action: complete_task(id: 1)
    expect: status == "completed", completed_at != null
```

## Test Infrastructure Checklist

Before writing any feature code, ensure:

- [ ] Test runner is configured and `test` command works
- [ ] CI runs tests on every push
- [ ] Test database (or equivalent) can be created/destroyed per test
- [ ] At least one integration test exercises the full stack
- [ ] Test utilities exist for common setup (create user, seed data, etc.)

## Flaky Test Policy

Flaky tests are worse than no tests — they train developers to ignore failures.

- If a test fails intermittently, fix it or delete it immediately
- Common causes: shared state, timing dependencies, port conflicts
- Use per-test isolation: unique database, random ports, fresh temp dirs
- Never add `retry` or `sleep` to fix flakiness — fix the root cause
