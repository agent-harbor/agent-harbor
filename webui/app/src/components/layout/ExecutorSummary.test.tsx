/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { cleanup, render, screen, waitFor } from '@solidjs/testing-library';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const getExecutorSummary = vi.hoisted(() => vi.fn());
const setActiveTeam = vi.hoisted(() => vi.fn());

vi.mock('~/lib/api', () => ({
  apiClient: {
    getExecutorSummary,
    setActiveTeam,
  },
}));

vi.mock('~/contexts/PlatformContext', () => ({
  usePlatform: () => ({ activeTeam: () => '11111111-1111-4111-8111-111111111111' }),
}));

import { ExecutorSummary } from './ExecutorSummary';

describe('ExecutorSummary', () => {
  beforeEach(() => {
    getExecutorSummary.mockReset();
    setActiveTeam.mockReset();
  });

  afterEach(() => {
    cleanup();
  });

  it('renders the empty fallback when the executor summary endpoint is unavailable', async () => {
    getExecutorSummary.mockRejectedValue(new Error('backend unavailable'));

    render(() => <ExecutorSummary />);

    await waitFor(() => {
      expect(screen.getByRole('button', { name: /no executors/i })).toBeInTheDocument();
    });
  });

  it('renders the loaded executor count when the endpoint responds', async () => {
    getExecutorSummary.mockResolvedValue({
      total: 3,
      available: 2,
      byOs: {
        linux: { total: 3, available: 2 },
      },
    });

    render(() => <ExecutorSummary />);

    await waitFor(() => {
      expect(screen.getByRole('button', { name: /2\/3 executors/i })).toBeInTheDocument();
    });
    expect(setActiveTeam).toHaveBeenCalledWith('11111111-1111-4111-8111-111111111111');
  });
});
