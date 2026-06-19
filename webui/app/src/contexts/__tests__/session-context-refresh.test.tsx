/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, waitFor } from '@solidjs/testing-library';
import { createEffect } from 'solid-js';
import { Effect } from 'effect';

import { ToastProvider } from '../ToastContext';
import { SessionProvider, useSession } from '../SessionContext';

const mocks = vi.hoisted(() => ({
  getLiveStore: vi.fn(),
  refreshSessions: vi.fn(),
  listSessions: vi.fn(),
  initialize: vi.fn(),
  stopSession: vi.fn(),
  cancelSession: vi.fn(),
}));

vi.mock('~/state/live-store', () => ({
  getLiveStore: mocks.getLiveStore,
}));

vi.mock('~/services/clock', async () => {
  const { Effect } = await import('effect');
  return {
    getLiveClock: () => ({
      setInterval: vi.fn(() => Effect.succeed(1)),
      clearInterval: vi.fn(() => Effect.succeed(undefined)),
    }),
  };
});

function SessionProbe() {
  const sessions = useSession();
  createEffect(() => {
    sessions.sessionsData();
  });
  return <button onClick={() => sessions.requestSessionsRefresh()}>Refresh</button>;
}

describe('SessionContext refresh behavior', () => {
  beforeEach(() => {
    mocks.getLiveStore.mockResolvedValue({
      refreshSessions: mocks.refreshSessions,
      listSessions: mocks.listSessions,
      initialize: mocks.initialize,
      stopSession: mocks.stopSession,
      cancelSession: mocks.cancelSession,
    });
    mocks.refreshSessions.mockReturnValue(Effect.succeed(undefined));
    mocks.listSessions.mockReturnValue([]);
  });

  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('refreshes once when the live store becomes ready', async () => {
    render(() => (
      <ToastProvider>
        <SessionProvider>
          <SessionProbe />
        </SessionProvider>
      </ToastProvider>
    ));

    await waitFor(() => {
      expect(mocks.refreshSessions).toHaveBeenCalledTimes(1);
    });
    await new Promise(resolve => setTimeout(resolve, 25));

    expect(mocks.refreshSessions).toHaveBeenCalledTimes(1);
  });
});
