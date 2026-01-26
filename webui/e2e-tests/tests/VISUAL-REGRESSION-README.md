# Visual Regression Tests (M14)

## Overview

This directory contains comprehensive Playwright screenshot-based visual regression tests for the Agent Harbor WebUI. These tests capture and compare visual states across different viewport sizes, themes, and UI states to detect unintended visual changes.

## Test File

- **`visual-regression.spec.ts`** - All 12 required M14 verification tests plus 2 responsive viewport tests

## Test Coverage

### Core Tests (12 Required)

1. **`test_visual_task_feed_light_theme`** - Task feed in light theme
2. **`test_visual_task_feed_dark_theme`** - Task feed in dark theme
3. **`test_visual_draft_card`** - Draft card with textarea, controls, save indicator
4. **`test_visual_active_session_card`** - Active session with 3 activity rows
5. **`test_visual_completed_session_card`** - Completed session with compact layout
6. **`test_visual_session_details_page`** - Full session details page
7. **`test_visual_diff_viewer`** - Diff viewer with file changes
8. **`test_visual_toast_error`** - Error toast notification
9. **`test_visual_toast_success`** - Success toast notification
10. **`test_visual_keyboard_selection_highlight`** - Keyboard selection styling (blue border/background)
11. **`test_visual_save_status_indicators`** - Draft save status indicators (unsaved/saving/saved/error)
12. **`test_visual_footer_shortcuts`** - Context-sensitive footer shortcuts

### Additional Tests (Responsive)

13. **`test_visual_responsive_mobile`** - Mobile viewport (390x844 - iPhone 12 Pro)
14. **`test_visual_responsive_tablet`** - Tablet viewport (768x1024 - iPad)

## Running Tests

### Prerequisites

1. **Servers must be running:**
   - SSR Server (port 3002) - WebUI application
   - Mock Server (port 3001) - API backend (or real access-point)

2. **Nix environment:**
   - Tests use Nix-provided Chromium browser via `PLAYWRIGHT_CHROMIUM_EXECUTABLE`
   - Ensure you're in the Nix dev shell: `direnv allow`

### Generate Baseline Snapshots

First time setup or after intentional visual changes:

```bash
# From webui/e2e-tests directory
just webui-test visual-regression --update-snapshots --project=visual-regression-tests
```

This creates baseline PNG files in `tests/visual-regression.spec.ts-snapshots/` directory.

### Run Visual Regression Tests

After baselines are generated, run tests to detect visual changes:

```bash
# Run all visual regression tests
just webui-test visual-regression --project=visual-regression-tests

# Run specific test
just webui-test visual-regression -g "test_visual_task_feed_light_theme"

# Run in headed mode (see browser)
just webui-test-headed visual-regression --project=visual-regression-tests

# Run in debug mode (step through)
just webui-test-debug visual-regression --project=visual-regression-tests
```

### View Results

If tests fail due to visual changes:

```bash
# View HTML report with visual diffs
just webui-test-report

# View failed test artifacts
ls webui/e2e-tests/test-results/
```

The report shows:

- **Expected** - Baseline screenshot
- **Actual** - Current screenshot
- **Diff** - Highlighted differences

## Test Architecture

### Configuration

Visual regression tests use a dedicated Playwright project in `playwright.config.ts`:

```typescript
{
  name: 'visual-regression-tests',
  use: {
    browserName: 'chromium',
    baseURL: 'http://localhost:3002',
    executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,
    screenshot: 'on',
  },
  testMatch: '**/visual-regression.spec.ts',
  expect: {
    toMatchSnapshot: {
      maxDiffPixels: 100, // Tolerance for font rendering differences
    },
  },
}
```

### Helper Functions

- **`waitForPageReady(page)`** - Ensures page fully loaded and stable
- **`setTheme(page, 'light' | 'dark')`** - Switch between light/dark themes
- **`triggerToast(page, type)`** - Inject toast notifications for testing

### Snapshot Naming

Snapshots are automatically named based on test name and stored in:

```
tests/visual-regression.spec.ts-snapshots/
├── task-feed-light-theme-chromium-linux.png
├── task-feed-dark-theme-chromium-linux.png
├── draft-card-chromium-linux.png
└── ...
```

Platform-specific suffixes (`-chromium-linux`, `-chromium-darwin`) ensure snapshots are compared correctly across environments.

## Testing Strategy

### Viewport Sizes

1. **Desktop (default):** 1280x720 - Standard desktop layout
2. **Mobile:** 390x844 - iPhone 12 Pro dimensions
3. **Tablet:** 768x1024 - iPad dimensions

### Theme Testing

All major components tested in both light and dark themes to ensure:

- Proper color contrast
- Correct theming variables applied
- No visual artifacts during theme switching

### State Coverage

Tests capture various UI states:

- Empty states (no sessions)
- Populated states (with drafts and sessions)
- Interactive states (keyboard selection, focus, hover)
- Dynamic states (toasts, save indicators, SSE updates)

## Snapshot Update Policy

### When to Update Snapshots

Update baseline snapshots when:

1. ✅ **Intentional visual changes** - New design, layout improvements, theme updates
2. ✅ **Component refactoring** - If visual output should remain identical, investigate first
3. ✅ **Browser/font updates** - Platform-specific rendering changes

### When NOT to Update Snapshots

❌ **Random failures** - Investigate flakiness before updating
❌ **Test bugs** - Fix the test, not the baseline
❌ **Unintended regressions** - Fix the code causing the regression

### Update Process

1. **Review changes carefully:**

   ```bash
   just webui-test-report  # View visual diffs
   ```

2. **Verify changes are intentional**
   - Check git diff for relevant code changes
   - Confirm with team if design changes were planned

3. **Update baselines:**

   ```bash
   just webui-test visual-regression --update-snapshots --project=visual-regression-tests
   ```

4. **Commit updated snapshots:**
   ```bash
   git add tests/visual-regression.spec.ts-snapshots/
   git commit -m "test(visual): Update baselines for [reason]"
   ```

## Troubleshooting

### Tests Fail with "Executable doesn't exist"

**Problem:** Chromium browser not found at expected Nix path

**Solution:**

```bash
# Ensure you're in Nix dev shell
direnv allow

# Verify PLAYWRIGHT_CHROMIUM_EXECUTABLE is set
echo $PLAYWRIGHT_CHROMIUM_EXECUTABLE

# If not set, reload environment
direnv reload
```

### Tests Fail with "maxDiffPixels exceeded"

**Problem:** More than 100 pixels differ between baseline and actual

**Solution:**

1. Review visual diff in HTML report: `just webui-test-report`
2. If changes are intentional, update baselines: `--update-snapshots`
3. If changes are bugs, fix the UI code causing the regression

### Flaky Visual Tests

**Problem:** Tests pass/fail inconsistently

**Solution:**

1. Increase wait times in `waitForPageReady()` helper
2. Ensure animations complete before screenshots: `page.waitForTimeout(500)`
3. Disable animations via CSS for snapshot tests
4. Increase `maxDiffPixels` tolerance if font rendering varies

### Snapshots Look Different Locally vs CI

**Problem:** Different rendering across environments

**Solution:**

- Use platform-specific baselines (already configured)
- Ensure CI uses same Nix browser as local environment
- Check font rendering differences (subpixel antialiasing)
- Consider Docker-based consistent rendering environment

## CI Integration

### GitHub Actions

```yaml
- name: Run Visual Regression Tests
  run: |
    just webui-test visual-regression --project=visual-regression-tests

- name: Upload Visual Diff Report
  if: failure()
  uses: actions/upload-artifact@v3
  with:
    name: visual-regression-report
    path: webui/e2e-tests/playwright-report/
```

### Pre-commit Hook

Add visual regression tests to pre-commit:

```yaml
- id: visual-regression-tests
  name: Visual Regression Tests
  entry: just webui-test visual-regression --project=visual-regression-tests
  language: system
  pass_filenames: false
  stages: [pre-push] # Run before push, not on every commit
```

## Maintenance

### Regular Tasks

1. **Update baselines** when design intentionally changes
2. **Review flaky tests** and improve stability
3. **Add new visual tests** for new components/features
4. **Archive old snapshots** when components are removed

### Best Practices

- ✅ **Test critical user-facing components** (task feed, cards, modals, toasts)
- ✅ **Use consistent viewport sizes** for reliable comparisons
- ✅ **Wait for page stability** before capturing screenshots
- ✅ **Test both themes** (light and dark)
- ✅ **Include responsive viewports** (mobile, tablet, desktop)
- ✅ **Document intentional changes** in commit messages

## References

- **Playwright Visual Comparisons:** <https://playwright.dev/docs/test-snapshots>
- **M14 Plan:** `specs/Public/WebUI-E2E-Testing.status.org` (lines 1760-1826)
- **Playwright Config:** `playwright.config.ts` (visual-regression-tests project)
- **Test Implementation:** `tests/visual-regression.spec.ts`

## Related Milestones

- **M13: Accessibility Tests** - Keyboard navigation, ARIA, screen reader support
- **M14: Visual Regression Tests** - Screenshot-based visual testing (this milestone)
- **M15: Performance Tests** - TTI, SSE latency, bundle size, memory profiling

## Support

For questions or issues:

1. Review this README
2. Check Playwright documentation
3. Examine existing test patterns in `tests/` directory
4. Contact WebUI team for design/visual questions
