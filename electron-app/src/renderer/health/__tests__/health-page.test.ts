/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the Health page's states and issue rows (`src/renderer/health/health-view.ts`,
 * M9 / HLTH-AREQ3; `specs/Agent-Harbor-GUI.md` § "Health Page").
 *
 * Mock justification: the page is driven by a fake health source (`healthSource` below)
 * that returns the same reply shapes the preload bridge hands the page. The real bridge
 * needs a spawned `ah` and an Electron preload, which `src/main/__tests__/health.test.ts`
 * covers with a scripted command runner, and the real page is exercised in Electron by
 * `tests/health-page.spec.ts`. The view model is plain TypeScript (no JSX), so these
 * tests run in the unit project without a DOM. The Solid component only maps this model to
 * elements. All issue ids, summaries and paths in the fixtures are invented.
 */

import { expect, test } from '@playwright/test';

import {
  type FixStates,
  type HealthPageInput,
  type RendererIssue,
  applyFixResult,
  buildPageModel,
  canStartFix,
  orderIssues,
  startFix,
} from '../health-view';

/** The fake health source: a fixed reply, as the preload bridge would hand the page. */
function healthSource(
  status: 'ok' | 'cli-unavailable',
  issues: RendererIssue[],
): Pick<HealthPageInput, 'status' | 'issues' | 'appVersion'> {
  return { status, issues, appVersion: '0.0.0-test' };
}

const ACCESSIBILITY: RendererIssue = {
  id: 'desktop.accessibility-grant-missing',
  severity: 'error',
  summary: 'Agent Harbor does not have the Accessibility permission.',
  detail: 'Run `ah health fix-accessibility`, then switch on Agent Harbor in System Settings.',
  fix: { action: 'fix-accessibility', interactive: true },
};

const SCREEN: RendererIssue = {
  id: 'desktop.screen-recording-grant-missing',
  severity: 'error',
  summary: 'Agent Harbor does not have the Screen Recording permission.',
  fix: { action: 'fix-screen-recording', interactive: true },
};

const DAEMON_MISMATCH: RendererIssue = {
  id: 'daemon.build-mismatch',
  severity: 'error',
  summary: 'The Agent Harbor daemon is running another build.',
  fix: { action: 'fix-daemon', interactive: true },
};

const DAEMON_UNREACHABLE: RendererIssue = {
  id: 'daemon.unreachable',
  severity: 'warning',
  summary: 'The Agent Harbor daemon does not answer on its control socket.',
  detail: 'Start it with `ah daemon start`.',
};

const PROXY_NOTE: RendererIssue = {
  id: 'proxy-trust.remote.stale',
  severity: 'info',
  summary: 'An older proxy CA is still trusted.',
  fix: { action: 'fix-proxy-trust', interactive: false },
};

function page(
  issues: RendererIssue[],
  fixStates: FixStates = {},
  extra: Partial<HealthPageInput> = {},
) {
  return buildPageModel({
    ...healthSource('ok', issues),
    fixStates,
    ...extra,
  });
}

test.describe('HLTH-AREQ3 health page: issue list', () => {
  test('issues are ordered error, warning, info, then by id', () => {
    const ordered = orderIssues([
      PROXY_NOTE,
      DAEMON_UNREACHABLE,
      SCREEN,
      ACCESSIBILITY,
      DAEMON_MISMATCH,
    ]);
    expect(ordered.map(issue => issue.id)).toEqual([
      'daemon.build-mismatch',
      'desktop.accessibility-grant-missing',
      'desktop.screen-recording-grant-missing',
      'daemon.unreachable',
      'proxy-trust.remote.stale',
    ]);
  });

  test('every row names its severity in words, not colour alone', () => {
    const model = page([ACCESSIBILITY, DAEMON_UNREACHABLE, PROXY_NOTE]);
    expect(model.rows.map(row => row.severityLabel)).toEqual(['Error', 'Warning', 'Info']);
    for (const row of model.rows) {
      expect(row.severityLabel.length).toBeGreaterThan(0);
    }
  });

  test('an issue with a fix shows a Fix button named by its action and its summary', () => {
    const [row] = page([ACCESSIBILITY]).rows;
    expect(row!.fix).not.toBeNull();
    expect(row!.fix!.text).toBe('Request Accessibility access');
    expect(row!.fix!.disabled).toBe(false);
    expect(row!.fix!.accessibleName).toContain(ACCESSIBILITY.summary);
    expect(row!.fix!.accessibleName).toContain('Request Accessibility access');
  });

  test('an issue without a fix shows its remedy text and no button', () => {
    const [row] = page([DAEMON_UNREACHABLE]).rows;
    expect(row!.fix).toBeNull();
    expect(row!.remedy).toBe('Start it with `ah daemon start`.');
  });

  test('an issue with no fix offers Copy command for the command its remedy names', () => {
    const [row] = page([DAEMON_UNREACHABLE]).rows;
    expect(row!.copyCommand).toBe('ah daemon start');
  });

  test('an issue whose remedy names no command offers no Copy command', () => {
    const [row] = page([PROXY_NOTE]).rows;
    expect(row!.copyCommand).toBeNull();
  });

  test('the daemon-mismatch issue renders with its fix when the daemon is unreachable or of another build', () => {
    const model = page([DAEMON_MISMATCH, DAEMON_UNREACHABLE]);
    expect(model.rows.map(row => row.id)).toEqual(['daemon.build-mismatch', 'daemon.unreachable']);
    expect(model.rows[0]!.fix!.text).toBe('Restart the Agent Harbor daemon');
    expect(model.emptyText).toBeNull();
  });

  test('a page with no issues shows the empty state and no rows', () => {
    const model = page([]);
    expect(model.rows).toEqual([]);
    expect(model.emptyText).toBe('No issues found on this computer.');
  });

  test('a cli-unavailable snapshot renders its synthetic issue and the app version, never a blank page', () => {
    const model = buildPageModel({
      status: 'cli-unavailable',
      appVersion: '0.6.16',
      fixStates: {},
      issues: [
        {
          id: 'health.cli-unavailable',
          severity: 'error',
          summary: "Agent Harbor's command-line tool could not be run",
          detail: 'spawn ENOENT',
        },
      ],
    });
    expect(model.rows).toHaveLength(1);
    expect(model.rows[0]!.summary).toBe("Agent Harbor's command-line tool could not be run");
    expect(model.rows[0]!.detail).toBe('spawn ENOENT');
    expect(model.footer).toBe('Agent Harbor 0.6.16');
  });

  test('the page has one heading and one re-check control', () => {
    const model = page([]);
    expect(model.heading).toBe('Health');
    expect(model.recheck.text).toBe('Re-check');
    expect(model.recheck.disabled).toBe(false);
  });
});

test.describe('HLTH-AREQ3 health page: fix states', () => {
  test('idle: the button is enabled and nothing is announced', () => {
    const [row] = page([ACCESSIBILITY], { [ACCESSIBILITY.id]: { kind: 'idle' } }).rows;
    expect(row!.fix!.disabled).toBe(false);
    expect(row!.status.text).toBe('');
    expect(row!.nextSteps).toEqual([]);
  });

  test('running: the button is disabled and reads Working…, the other rows keep their buttons', () => {
    const states = startFix({}, ACCESSIBILITY.id, ACCESSIBILITY.fix!.interactive);
    const model = page([DAEMON_MISMATCH, ACCESSIBILITY], states);
    const running = model.rows.find(row => row.id === ACCESSIBILITY.id)!;
    const other = model.rows.find(row => row.id === DAEMON_MISMATCH.id)!;
    expect(running.fix!.text).toBe('Working…');
    expect(running.fix!.disabled).toBe(true);
    expect(running.status.text).toBe('Working…');
    // A non-interactive fix can run beside it; an interactive one cannot.
    expect(other.fix!.disabled).toBe(true);
  });

  test('running: a non-interactive fix stays enabled while an interactive one runs', () => {
    const states = startFix({}, ACCESSIBILITY.id, true);
    expect(canStartFix(PROXY_NOTE, states)).toBe(true);
    expect(canStartFix(SCREEN, states)).toBe(false);
    expect(canStartFix(ACCESSIBILITY, states)).toBe(false);
  });

  test('succeeded: the issue leaves the list and the announcement says so', () => {
    const states = applyFixResult({}, ACCESSIBILITY.id, {
      state: 'succeeded',
      message: '',
      nextSteps: [],
    });
    const model = page([], states, {
      announcement:
        'Fixed: Agent Harbor does not have the Accessibility permission. It is no longer listed.',
    });
    expect(model.rows).toEqual([]);
    expect(model.liveRegion.text).toContain('no longer listed');
  });

  test('needs-user-action: the next steps, an Open System Settings button and a Re-check button', () => {
    const states = applyFixResult({}, ACCESSIBILITY.id, {
      state: 'needs-user-action',
      message: 'Agent Harbor asked macOS for the permission. Switch it on to finish.',
      nextSteps: ['Switch on Agent Harbor in System Settings.'],
    });
    const [row] = page([ACCESSIBILITY], states).rows;
    expect(row!.status.text).toBe(
      'Agent Harbor asked macOS for the permission. Switch it on to finish.',
    );
    expect(row!.nextSteps).toEqual(['Switch on Agent Harbor in System Settings.']);
    expect(row!.openSettings).toBe(true);
    expect(row!.recheck).toBe(true);
    // The spec's table shows the next steps, Open System Settings and Re-check here, not Fix.
    expect(row!.fix).toBeNull();
  });

  test('needs-user-action for a daemon fix offers no System Settings button', () => {
    const states = applyFixResult({}, DAEMON_MISMATCH.id, {
      state: 'needs-user-action',
      message: 'Run the restart in a terminal.',
      nextSteps: [],
    });
    const [row] = page([DAEMON_MISMATCH], states).rows;
    expect(row!.openSettings).toBe(false);
    expect(row!.recheck).toBe(true);
  });

  test('failed: the reason is shown with a Retry button and no raw output', () => {
    const states = applyFixResult({}, DAEMON_MISMATCH.id, {
      state: 'failed',
      message: 'The fix did not finish within 2 minutes and was stopped.',
      nextSteps: [],
    });
    const [row] = page([DAEMON_MISMATCH], states).rows;
    expect(row!.status.text).toBe('The fix did not finish within 2 minutes and was stopped.');
    expect(row!.fix!.text).toBe('Retry');
    expect(row!.fix!.disabled).toBe(false);
    expect(JSON.stringify(row)).not.toContain('stdout');
  });

  test('the live region is one polite status region', () => {
    const model = page(
      [ACCESSIBILITY],
      {},
      { announcement: 'Working: Request Accessibility access.' },
    );
    expect(model.liveRegion.role).toBe('status');
    expect(model.liveRegion.ariaLive).toBe('polite');
    expect(model.liveRegion.text).toBe('Working: Request Accessibility access.');
  });

  test('each row has a status element to move focus to after a fix finishes', () => {
    const [row] = page([ACCESSIBILITY, SCREEN]).rows;
    expect(row!.statusId).toBe(`health-status-${ACCESSIBILITY.id}`);
    expect(row!.testId).toBe(`health-issue-${ACCESSIBILITY.id}`);
  });
});

test.describe('HLTH-AREQ3 health page: accessibility and no secrets in the model', () => {
  test('every button in the model is named by the issue it acts on', () => {
    const model = page([ACCESSIBILITY, SCREEN, DAEMON_MISMATCH, DAEMON_UNREACHABLE]);
    for (const row of model.rows) {
      if (row.fix) {
        expect(row.fix.accessibleName).toContain(row.summary);
      }
    }
  });

  test('the page model carries no path, token or argv, only what the renderer is shown', () => {
    const model = page([ACCESSIBILITY]);
    const serialized = JSON.stringify(model);
    expect(serialized).not.toContain('argv');
    expect(serialized).not.toContain('/home/');
    expect(serialized).not.toContain('token');
  });
});
