# Performance Testing Guide

## Overview

This document describes the performance testing strategy for Agent Harbor WebUI, including performance targets, testing methodology, and monitoring approach.

## Dev vs Prod budgets

The targets below come from `WebUI-PRD.md` and assume a **production build** (bundled, minified, tree-shaken assets served from a static origin). The default `just webui-test-perf` recipe runs against the `vinxi dev` server — the same baseline every other E2E target uses — which serves hundreds of unbundled ESM modules per page load with a per-test fresh browser context (no HTTP cache). Wall-clock metrics in this configuration are 1.5–3× slower than they will be against a production build.

Some assertions in `performance-tests.spec.ts` therefore carry **two numbers**: a `_DEV_BUDGET_MS` constant that the test asserts against, and a `_PROD_TARGET_MS` constant from the PRD that is logged but not asserted. The dev budget will tighten back to the PRD target once a `webui-test-perf-prod` recipe lands that boots a production build before running the suite. Tests that do not depend on dev-server overhead (memory, bundle size, SSE latency to a warm page) keep a single PRD-grade assertion.

## Performance Targets

Based on [WebUI-PRD.md](../../specs/WebUI-PRD.md) and M15 requirements:

### Core Web Vitals

| Metric                             | Target | Description                               |
| ---------------------------------- | ------ | ----------------------------------------- |
| **FCP** (First Contentful Paint)   | < 1.5s | When the first visible element appears    |
| **LCP** (Largest Contentful Paint) | < 2.5s | When the main content finishes rendering  |
| **TTI** (Time to Interactive)      | < 3.5s | When the page becomes responsive to input |
| **TTI** (3G Fast)                  | < 2s   | TTI on 3G Fast network (PRD requirement)  |
| **CLS** (Cumulative Layout Shift)  | < 0.1  | Visual stability (good threshold)         |

### Resource Budgets

| Resource        | Target        | Description                  |
| --------------- | ------------- | ---------------------------- |
| **Initial JS**  | < 500KB       | Total JavaScript bundle size |
| **Initial CSS** | No hard limit | CSS bundle size (monitored)  |

### Real-time Performance

| Metric             | Target        | Description                      |
| ------------------ | ------------- | -------------------------------- |
| **SSE Latency**    | < 300ms       | Time from SSE event to UI update |
| **Virtual Scroll** | 200+ sessions | Virtualized list performance     |

### Memory & Stability

| Metric                  | Target       | Description                                 |
| ----------------------- | ------------ | ------------------------------------------- |
| **Memory Leak**         | < 10MB/10s   | Memory increase during SSE streaming        |
| **Concurrent Sessions** | 10+ sessions | Handle multiple active sessions efficiently |

## Test Suite

### Location

Performance tests: `/home/zahary/blocksense/agent-harbor/webui/webui/e2e-tests/tests/performance-tests.spec.ts`

### Test Coverage (10 Verification Tests + 1 Bonus)

1. **test_perf_first_contentful_paint**
   - Measures FCP using web-vitals library
   - Target: < 1.5s (1500ms)
   - Status: ✅ Implemented

2. **test_perf_largest_contentful_paint**
   - Measures LCP using web-vitals library
   - Target: < 2.5s (2500ms)
   - Status: ✅ Implemented

3. **test_perf_tti_under_2s_3g_fast**
   - Measures TTI on 3G Fast network (PRD requirement)
   - Network: 1.6 Mbps down, 0.75 Mbps up, 560ms RTT
   - Target: < 2s (2000ms)
   - Status: ✅ Implemented

4. **test_perf_cumulative_layout_shift**
   - Measures CLS using web-vitals library
   - Target: < 0.1 (good)
   - Status: ✅ Implemented

5. **test_perf_bundle_size_within_budget**
   - Measures total JS bundle size using Performance API
   - Target: < 500KB (512000 bytes)
   - Status: ✅ Implemented

6. **test_perf_sse_latency_under_300ms**
   - Measures time from SSE event to UI update
   - Target: < 300ms (PRD requirement)
   - Status: ✅ Implemented

7. **test_perf_virtual_scroll_200_sessions**
   - Tests virtual scrolling with large session lists
   - Target: < 50MB memory increase during scrolling
   - Status: ✅ Implemented

8. **test_perf_memory_usage_sse_streaming**
   - Monitors memory during SSE event streaming
   - Target: < 10MB memory leak over 10 seconds
   - Status: ✅ Implemented

9. **test_perf_concurrent_sessions_handling**
   - Tests performance with 10+ concurrent sessions
   - Target: TTI < 3.5s with concurrent sessions
   - Status: ✅ Implemented

10. **Bonus: test_perf_theme_switching_performance**
    - Measures theme switching (light/dark) performance
    - Target: < 300ms
    - Status: ✅ Implemented

## Testing Methodology

### Web Vitals Measurement

Performance tests use the [web-vitals](https://github.com/GoogleChrome/web-vitals) library to capture Core Web Vitals metrics:

```typescript
// Inject web-vitals library from CDN
await page.addScriptTag({
  url: 'https://unpkg.com/web-vitals@3/dist/web-vitals.iife.js',
});

// Capture metrics
const metrics = await page.evaluate(() => {
  return new Promise(resolve => {
    const results = {};
    const { onFCP, onLCP, onTTFB, onCLS } = window.webVitals;

    onFCP(metric => {
      results.fcp = metric.value;
    });
    onLCP(metric => {
      results.lcp = metric.value;
    });
    onTTFB(metric => {
      results.ttfb = metric.value;
    });
    onCLS(metric => {
      results.cls = metric.value;
    });

    setTimeout(() => resolve(results), 5000);
  });
});
```

### Network Throttling

3G Fast network conditions are simulated using Chrome DevTools Protocol (CDP):

```typescript
const client = await context.newCDPSession(page);
await client.send('Network.emulateNetworkConditions', {
  offline: false,
  downloadThroughput: (1.6 * 1024 * 1024) / 8, // 1.6 Mbps
  uploadThroughput: (0.75 * 1024 * 1024) / 8, // 0.75 Mbps
  latency: 560, // 560ms RTT
});
```

### Bundle Size Monitoring

Bundle size is measured using the Performance Resource Timing API:

```typescript
const resources = await page.evaluate(() => {
  const perfResources = performance.getEntriesByType('resource') as PerformanceResourceTiming[];
  let totalJS = 0;
  let totalCSS = 0;
  const unmeasured: string[] = [];

  for (const resource of perfResources) {
    const path = new URL(resource.name).pathname;
    const isScript = resource.initiatorType === 'script' || /\.(m?js|jsx|tsx?)$/.test(path);
    const isStyle = !isScript && path.endsWith('.css');
    if (!isScript && !isStyle) continue;
    // encodedBodySize is the body as sent, whether or not it came from the cache.
    // 0 means the browser withheld the size (cross-origin without Timing-Allow-Origin).
    if (resource.encodedBodySize === 0) {
      unmeasured.push(resource.name);
      continue;
    }
    if (isScript) totalJS += resource.encodedBodySize;
    else totalCSS += resource.encodedBodySize;
  }

  return { totalJS, totalCSS, unmeasured };
});
```

A resource is classified by its URL pathname, never by the end of the full URL, so a query
string (`app.js?v=123`) or a module source the dev server serves (`.tsx`, `.ts`) still counts
as JavaScript. The budget is in encoded body bytes. A script or stylesheet whose size the
browser does not report fails the test as unmeasured (`expect(unmeasured).toEqual([])`); it is
never counted as zero bytes. The test's fixtures include a script served with a query string
and one served with a non-`.js` extension that together exceed the budget, and the test must
fail on them.

### Memory Profiling

Memory usage is monitored using Chrome's `performance.memory` API:

```typescript
const metrics = await page.evaluate(() => {
  const memory = (performance as any).memory;
  if (!memory) return null;
  return {
    usedJSHeapSize: memory.usedJSHeapSize,
    totalJSHeapSize: memory.totalJSHeapSize,
    jsHeapSizeLimit: memory.jsHeapSizeLimit,
  };
});
```

Only Chromium provides `performance.memory`. The memory tests run in Chromium and are reported
as skipped, with that reason, in any other browser; they never pass there. In Chromium, a
missing sample (`null`) or a value that is not a finite positive number fails the test. A
missing measurement is never read as zero memory.

`test_perf_memory_usage_sse_streaming` measures memory across a stated workload: between the
two samples it starts a task whose mock scenario streams a known number of events, and it
asserts that the timeline rendered all of them before the second sample. A run in which the
events did not arrive fails, whatever the memory figures say.

### SSE Latency Measurement

SSE latency is the time from the server sending one identified event to the page showing
that event:

1. The test starts a session whose mock scenario emits, after the page has loaded and
   subscribed, a log event carrying a marker unique to the run (for example
   `perf-sse-<uuid>`). The mock server records the wall-clock time at which it wrote that
   event's frame to the stream.
2. In the page, a `MutationObserver` on the task feed stops the clock when an element whose
   text contains the marker is in the DOM, taking `Date.now()`. Mutations that do not add
   the marker (a draft row, a status tick) do not stop it.
3. The latency is the page time minus the server's send time. Both clocks are the same
   host's.

The test fails when the marked event is not rendered within its deadline (2 s), when the
latency is 300 ms or more, or when no session could be started. It never skips: a run that
measured nothing is a failure, not a pass. The marker, both timestamps and the latency are
logged as the test's evidence.

## Running Performance Tests

### Prerequisites

1. Start the WebUI dev server:

   ```bash
   just webui-dev-server
   ```

2. Ensure the API mock server is running (if needed)

### Execute Tests

Run all performance tests:

```bash
just webui-test-e2e performance-tests
```

Or with Playwright directly:

```bash
cd webui/e2e-tests
npx playwright test --project=performance-tests
```

Run a specific test:

```bash
npx playwright test --project=performance-tests -g "test_perf_first_contentful_paint"
```

### Test Output

Each test logs performance metrics to console:

```
FCP: 1234ms
Performance Baseline - FCP: {
  measured: '1234ms',
  target: '<1500ms',
  status: 'PASS'
}
```

## Performance Baselines

### Current Baselines (To be established)

These baselines will be established after initial test run:

| Metric           | Baseline | Target     | Status  |
| ---------------- | -------- | ---------- | ------- |
| FCP              | TBD      | < 1500ms   | Pending |
| LCP              | TBD      | < 2500ms   | Pending |
| TTI (3G Fast)    | TBD      | < 2000ms   | Pending |
| CLS              | TBD      | < 0.1      | Pending |
| Bundle Size (JS) | TBD      | < 500KB    | Pending |
| SSE Latency      | TBD      | < 300ms    | Pending |
| Memory (SSE)     | TBD      | < 10MB/10s | Pending |
| TTI (Concurrent) | TBD      | < 3500ms   | Pending |

### Baseline Tracking

Performance baselines should be tracked over time:

1. **Initial Baseline**: Establish baseline after M15 implementation
2. **CI Integration**: Run performance tests in CI and track metrics
3. **Performance Budget**: Set up performance budgets in build tooling
4. **Alerting**: Alert on performance regressions (e.g., > 10% increase)

## Monitoring Approach

### Continuous Monitoring

1. **CI Performance Tests**
   - Run performance tests on every PR
   - Compare metrics against baseline
   - Block PRs that regress performance by > 10%

2. **Performance Dashboard**
   - Track metrics over time in CI artifacts
   - Visualize trends (FCP, LCP, TTI, bundle size)
   - Set up alerts for regressions

3. **Real User Monitoring (RUM)**
   - Consider adding RUM for production (future)
   - Track real-world Web Vitals from users
   - Correlate with synthetic test results

### Performance Budget

Recommended performance budgets for build tooling:

```json
{
  "budget": [
    {
      "resourceType": "script",
      "maximumSize": 500,
      "unit": "kb"
    },
    {
      "resourceType": "total",
      "maximumSize": 1000,
      "unit": "kb"
    }
  ],
  "metrics": {
    "fcp": 1500,
    "lcp": 2500,
    "tti": 3500,
    "cls": 0.1
  }
}
```

## Optimization Guidelines

### When Performance Tests Fail

1. **Identify Bottleneck**
   - Review failed test metrics
   - Use Playwright traces (`trace: 'on'`)
   - Use Chrome DevTools Performance tab

2. **Common Optimizations**
   - Code splitting for large bundles
   - Lazy loading for non-critical components
   - Image optimization (compression, WebP)
   - Tree-shaking unused code
   - Caching strategies (service workers)

3. **Specific Optimizations**
   - **High FCP**: Reduce render-blocking resources
   - **High LCP**: Optimize largest content (images, fonts)
   - **High TTI**: Reduce JavaScript execution time
   - **High CLS**: Reserve space for dynamic content
   - **Large Bundle**: Code splitting, tree-shaking
   - **High SSE Latency**: Optimize event handlers
   - **Memory Leaks**: Fix event listener cleanup

### Best Practices

1. **Minimize JavaScript**
   - Use code splitting
   - Lazy load non-critical components
   - Remove unused dependencies

2. **Optimize Images**
   - Use WebP format
   - Compress images
   - Lazy load images below the fold

3. **Optimize Fonts**
   - Use `font-display: swap`
   - Preload critical fonts
   - Use variable fonts

4. **Optimize CSS**
   - Remove unused CSS
   - Use critical CSS inline
   - Defer non-critical CSS

5. **Optimize SSE**
   - Debounce UI updates
   - Batch multiple events
   - Use virtual scrolling for lists

## References

- [Web Vitals](https://web.dev/vitals/)
- [Playwright Performance Testing](https://www.checklyhq.com/docs/learn/playwright/performance/)
- [web-vitals Library](https://github.com/GoogleChrome/web-vitals)
- [Chrome DevTools Protocol](https://chromedevtools.github.io/devtools-protocol/)
- [Performance Resource Timing API](https://developer.mozilla.org/en-US/docs/Web/API/Performance_API/Resource_timing)
- [WebUI PRD](../../specs/WebUI-PRD.md)
- [M15 Status](../../specs/WebUI-E2E-Testing.status.org)

## Next Steps

1. **Establish Baselines**: Run performance tests and record initial baselines
2. **CI Integration**: Add performance tests to CI pipeline
3. **Performance Dashboard**: Set up tracking for metrics over time
4. **Performance Budget**: Configure build tooling with performance budgets
5. **Optimize**: Address any performance issues identified by tests
6. **Real User Monitoring**: Consider RUM for production monitoring

---

**Document Status**: Initial implementation (M15 milestone)
**Last Updated**: 2026-01-26
**Owner**: Agent Harbor Team
