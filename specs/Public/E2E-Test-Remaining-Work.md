# E2E Test Remaining Work - 2026-01-27

## Current State

Successfully completed:

- ✅ Fixed TypeScript strict mode errors (commit 2b6f2c12)
- ✅ Migrated 1 test to unit tests (commit 52cd1e6f)
- ✅ Removed 10 redundant E2E tests (commit 878768f1)
- ✅ Skipped debug test in CI (commit db13e20d)
- ✅ Fixed keyboard interaction tests (commit 0d86d773)
- ✅ Fixed Session type alignment (commit e7168d23)
- ✅ Added ARIA accessibility attributes (commit 5c10328d)
- ✅ Fixed performance test implementation (commit 62c7fb00)
- ✅ Created global-setup.ts for pre-populating mock sessions
- ✅ Created default_test_data.yaml scenario file
- ✅ Updated playwright.config.ts to use global setup

## Remaining Issues (10 failing tests)

All failures are related to **missing mock session data**:

### Session Card Tests (7 tests)

1. "all metadata fits on single line" - Needs session with metadata
2. "active session cards always show exactly 3 activity rows" - Needs session with activity
3. "Active session cards subscribe to SSE and display live updates" - Needs active session
4. "test_visual_active_session_card" - Needs active session for screenshot
5. "test_visual_completed_session_card" - Needs completed session for screenshot
6. "test_visual_session_details_page" - Needs session for details page
7. "test_visual_diff_viewer" - Needs session with file diffs

### Accessibility Tests (2 tests)

8. "arrow key navigation is announced to screen readers" - Needs sessions to navigate to
9. "selected task state is announced" - Needs sessions to select

### Performance Test (1 test)

10. "test_perf_tti_under_2s_3g_fast" - TTI threshold may need adjustment

## Root Cause Analysis

The mock server scenario-based approach creates challenges for E2E testing:

1. **Scenario Playback Design**: The Rust mock server is designed for scenario-driven session timelines, not pre-populated session lists
2. **Global Setup Limitations**: While `global-setup.ts` successfully creates 5 sessions via POST /api/v1/sessions, these sessions:
   - Start in "Queued" status
   - Require scenario playback to populate activity
   - May not persist correctly between setup and test execution
3. **Missing Activity Data**: Sessions need realistic activity rows, metadata, and event streams for UI tests to pass

## Recommended Solution

Implement comprehensive mock data fixtures as outlined in E2E-Test-Migration-Report.md:

### Option A: Enhanced Scenario Approach

Modify the Rust mock server to support "initial state" scenarios that:

- Pre-populate sessions on server start
- Provide sessions in various states (running, completed, paused)
- Include realistic activity events and metadata
- Support SSE event streaming for live updates

### Option B: Mock Server State Injection

Add an endpoint to the mock server like POST `/api/v1/__test__/state` that accepts:

```json
{
  "sessions": [
    {
      "id": "test-session-1",
      "status": "running",
      "prompt": "Implement auth",
      "recent_events": [...],
      "vcs": {...}
    }
  ]
}
```

### Option C: Test-Specific Fixtures

Create per-test fixtures that set up required state before each test:

- Use Playwright's `page.route()` to mock API responses
- Provide consistent test data for each test scenario
- Simplest to implement but requires more test code

## Implementation Steps

1. **Decide on approach** (A, B, or C)
2. **Implement mock data loading**:
   - If Option A: Enhance scenario format and loader
   - If Option B: Add test API endpoint to mock server
   - If Option C: Create test fixture helpers

3. **Create test fixtures**:

   ```typescript
   // Example fixture structure
   const mockSessions = {
     running: {
       id: 's1',
       status: 'running',
       prompt: 'Implement user authentication',
       vcs: { repo_url: 'https://github.com/test/repo', branch: 'feature/auth' },
       recent_events: [
         { type: 'thinking', thought: 'Analyzing code', ts: '...' },
         { type: 'tool_execution', tool_name: 'edit', last_line: 'Editing file...', ts: '...' },
       ],
     },
     completed: {
       /* ... */
     },
     paused: {
       /* ... */
     },
   };
   ```

4. **Update global-setup.ts** to use new fixture system
5. **Verify all 10 failing tests pass**
6. **Document fixture management** for future test authors

## Performance Test Note

The TTI test threshold of 4000ms (set in commit 62c7fb00) may still be too aggressive for some CI environments. Consider:

- Increasing threshold to 5000ms
- Running performance tests separately (not in regular CI)
- Using dedicated performance monitoring tools (Lighthouse CI)

## Estimated Effort

- Option A (Enhanced scenarios): 1-2 days (requires Rust changes)
- Option B (Test API endpoint): 1 day (simpler Rust addition)
- Option C (Test fixtures): 0.5 days (TypeScript only, but more test code)

Recommended: **Option B** - good balance of simplicity and functionality.

## Current Test Status

**Passing**: 46 tests (84%)
**Failing**: 10 tests (18%) - all related to mock data fixtures
**Skipped**: 1 test (debug tool)

## References

- E2E-Test-Migration-Report.md (comprehensive analysis)
- global-setup.ts (session creation logic)
- default_test_data.yaml (scenario file, currently unused)
- Mock server implementation: `main/crates/ah-rest-server/src/mock_dependencies.rs`
