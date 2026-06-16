/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';

import { SessionTimelineScrubber } from '../SessionTimelineScrubber';
import type { SessionTimeline } from '~/viewmodel/timeline-vm';

const timeline: SessionTimeline = {
  currentMomentId: 'head',
  totalDuration: 30,
  moments: [
    {
      id: 'base',
      sessionId: 'session-1',
      label: 'base',
      timestamp: '2026-01-01T00:00:00.000Z',
      isBranchPoint: false,
    },
    {
      id: 'midpoint',
      sessionId: 'session-1',
      label: 'named midpoint',
      timestamp: '2026-01-01T00:00:10.000Z',
      snapshotId: 'snapshot-midpoint',
      isBranchPoint: true,
    },
    {
      id: 'head',
      sessionId: 'session-1',
      label: 'head',
      timestamp: '2026-01-01T00:00:30.000Z',
      isBranchPoint: false,
    },
  ],
};

describe('SessionTimelineScrubber', () => {
  afterEach(() => {
    cleanup();
  });

  it('keeps the branch context menu above the click-away backdrop', async () => {
    const onCreateBranch = vi.fn();
    render(() => <SessionTimelineScrubber timeline={timeline} onCreateBranch={onCreateBranch} />);

    const marker = screen.getByTestId('moment-marker-midpoint');
    await fireEvent.contextMenu(marker);

    const branchButton = screen.getByRole('button', { name: 'Create Branch' });
    expect(branchButton).toBeTruthy();
    expect(marker.parentElement?.className).toContain('z-30');

    await fireEvent.click(branchButton);
    expect(onCreateBranch).toHaveBeenCalledWith('midpoint');
  });
});
