/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PlanPhaseTimeline component tests (IP-M12).
 *
 * Verifies the load-bearing
 * `e2e_webui_phase_events_render_live` deliverable: an in-flight
 * sequence of phase events emitted by the planning Loop Driver
 * renders into a live phase timeline with the correct `active` /
 * `done` / `pending` statuses.
 *
 * The view is intentionally dumb — phase classification lives in
 * `buildPhaseTimeline` (verified by `plan-modal-vm.test.ts`). This
 * test feeds the component the output of that helper to verify the
 * rendered DOM exposes the canonical phase names and statuses via
 * data attributes (so downstream Playwright E2E tests can assert
 * against them).
 */

import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, render, screen } from '@solidjs/testing-library';
import { PlanPhaseTimeline } from '@agent-harbor/webui-shared/components/common/PlanPhaseTimeline';
import { buildPhaseTimeline } from '@agent-harbor/webui-shared/viewmodel/plan-modal-vm';

describe('PlanPhaseTimeline component', () => {
  afterEach(() => cleanup());

  it('renders all six canonical phases when the timeline is empty', () => {
    render(() => <PlanPhaseTimeline rows={buildPhaseTimeline([])} />);
    const rows = screen.getAllByTestId('plan-phase-row');
    const phases = rows.map(r => r.getAttribute('data-phase'));
    expect(phases).toEqual(['Discovery', 'Draft', 'Review', 'Fix', 'FinalReview', 'Report']);
    expect(rows.every(r => r.getAttribute('data-status') === 'pending')).toBe(true);
  });

  /**
   * Load-bearing assertion for IP-M12 ::
   * `e2e_webui_phase_events_render_live`. As the Loop Driver advances
   * through Discovery → Draft → Review 1 → Fix 1 → Review 2, the
   * timeline must mark earlier rows `done`, the latest `active`, and
   * future rows `pending`.
   */
  it('e2e_webui_phase_events_render_live: marks phases active/done/pending from the event stream', () => {
    const rows = buildPhaseTimeline([
      { phase: 'Discovery', ts: 1 },
      { phase: 'Draft', ts: 2 },
      { phase: 'Review', iteration: 1, ts: 3 },
      { phase: 'Fix', iteration: 1, ts: 4 },
      { phase: 'Review', iteration: 2, ts: 5 },
    ]);
    render(() => <PlanPhaseTimeline rows={rows} />);

    const find = (phase: string, iter?: string) =>
      screen
        .getAllByTestId('plan-phase-row')
        .find(
          r =>
            r.getAttribute('data-phase') === phase &&
            r.getAttribute('data-iteration') === (iter ?? ''),
        );

    expect(find('Discovery')!.getAttribute('data-status')).toBe('done');
    expect(find('Draft')!.getAttribute('data-status')).toBe('done');
    expect(find('Review', '1')!.getAttribute('data-status')).toBe('done');
    expect(find('Fix', '1')!.getAttribute('data-status')).toBe('done');
    expect(find('Review', '2')!.getAttribute('data-status')).toBe('active');
    expect(find('FinalReview')!.getAttribute('data-status')).toBe('pending');
    expect(find('Report')!.getAttribute('data-status')).toBe('pending');

    // Each row's label uses the human-friendly form (e.g. "Final Review").
    expect(find('FinalReview')!.textContent).toContain('Final Review');
    expect(find('Review', '2')!.textContent).toContain('Review 2');
  });
});
