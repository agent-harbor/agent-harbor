/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { cleanup, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { TaskHealthChips } from '@agent-harbor/webui-shared/components/task-details/TaskHealthChips';
import type { TaskHealthChips as TaskHealthChipsVM } from '@agent-harbor/webui-shared/viewmodel/task-health-chips-vm';

describe('TaskHealthChips', () => {
  afterEach(() => {
    cleanup();
  });

  const chips: TaskHealthChipsVM = {
    haltsPrevented: {
      icon: 'halts-prevented',
      count: 0,
      label: '0 halts prevented',
      testId: 'task-health-chip-halts-prevented',
      nav: {
        target: 'analytics-session',
        sessionId: 'session-1',
        route: '/analytics/sessions/session-1',
      },
      popupRows: [],
    },
    changesRecorded: {
      icon: 'changes-recorded',
      count: 0,
      label: '0 snapshots recorded · 0 B',
      diskBytes: 0,
      diskLabel: '0 B',
      shown: true,
      testId: 'task-health-chip-changes-recorded',
      nav: {
        target: 'snapshot-browser',
        sessionId: 'session-1',
        route: '/tasks/task-1?panel=snapshots',
      },
    },
  };

  it('keeps mobile health chips compact while preserving accessible labels', () => {
    render(() => <TaskHealthChips chips={chips} onActivate={vi.fn()} />);

    const container = screen.getByTestId('task-health-chips');
    expect(container.className).toContain('flex-wrap');
    expect(container.className).toContain('gap-1');
    expect(container.className).toContain('sm:gap-2');

    const halts = screen.getByTestId('task-health-chip-halts-prevented');
    const changes = screen.getByTestId('task-health-chip-changes-recorded');

    expect(halts.getAttribute('aria-label')).toBe('0 halts prevented');
    expect(changes.getAttribute('aria-label')).toBe('0 snapshots recorded · 0 B');
    // No symbol before either count (the operator, 2026-11-19): each label
    // is its chip's only content, at every width.
    expect(halts.textContent).toBe('0 halts prevented');
    expect(halts.querySelector('[aria-hidden="true"]')).toBeNull();
    expect(changes.textContent).toBe('0 snapshots recorded · 0 B');
    expect(changes.querySelector('[aria-hidden="true"]')).toBeNull();
  });
});
