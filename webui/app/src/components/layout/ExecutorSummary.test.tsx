/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { cleanup, render, screen, waitFor } from '@solidjs/testing-library';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('~/contexts/PlatformContext', () => ({
  usePlatform: () => ({ activeTeam: () => '11111111-1111-4111-8111-111111111111' }),
}));

import type { ExecutorSummaryService } from '~/services/executor-summary';

import { ExecutorSummary } from './ExecutorSummary';

describe('ExecutorSummary', () => {
  const read = vi.fn<ExecutorSummaryService>();

  beforeEach(() => {
    read.mockReset();
  });

  afterEach(() => {
    cleanup();
  });

  it('renders the empty fallback when the executor summary endpoint is unavailable', async () => {
    read.mockRejectedValue(new Error('backend unavailable'));

    render(() => <ExecutorSummary read={read} />);

    await waitFor(() => {
      expect(screen.getByRole('button', { name: /no executors/i })).toBeInTheDocument();
    });
  });

  // specs/Design-System/WebUI/dashboard.md DASH-38: a summary that cannot be
  // read shows "Executors unavailable", never the empty state. Expected to fail
  // while the fetcher turns a failed request into the empty summary; the fix
  // turns this into a plain `it` and retires the empty-fallback test above.
  it.fails(
    'says the summary is unavailable, not that there are no executors, when the endpoint fails',
    async () => {
      read.mockRejectedValue(new Error('backend unavailable'));

      render(() => <ExecutorSummary read={read} />);

      await waitFor(() => {
        expect(screen.getByRole('button', { name: /executors unavailable/i })).toBeInTheDocument();
      });
      expect(screen.queryByRole('button', { name: /no executors/i })).toBeNull();
    },
  );

  it('renders the loaded executor count when the endpoint responds', async () => {
    read.mockResolvedValue({
      total: 3,
      available: 2,
      byOs: {
        linux: { total: 3, available: 2 },
      },
    });

    render(() => <ExecutorSummary read={read} />);

    await waitFor(() => {
      expect(screen.getByRole('button', { name: /2\/3 executors/i })).toBeInTheDocument();
    });
    expect(read).toHaveBeenCalledWith('11111111-1111-4111-8111-111111111111');
  });
});
