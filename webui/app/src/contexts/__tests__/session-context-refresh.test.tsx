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

vi.mock('@agent-harbor/webui-shared/services/clock', async () => {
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

/** Exposes the context's controls to the tests below. */
let controls: ReturnType<typeof useSession> | undefined;
function ControlsProbe() {
  controls = useSession();
  createEffect(() => {
    controls?.sessionsData();
  });
  return null;
}

describe('SessionContext paging and the status filter (WebUI-PRD "Sessions beside tasks")', () => {
  beforeEach(() => {
    controls = undefined;
    mocks.getLiveStore.mockResolvedValue({
      refreshSessions: mocks.refreshSessions,
      listSessions: mocks.listSessions,
      initialize: mocks.initialize,
      stopSession: mocks.stopSession,
      cancelSession: mocks.cancelSession,
    });
    mocks.refreshSessions.mockReturnValue(Effect.succeed(579));
    mocks.listSessions.mockReturnValue([]);
  });

  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  const mount = () =>
    render(() => (
      <ToastProvider>
        <SessionProvider>
          <ControlsProbe />
        </SessionProvider>
      </ToastProvider>
    ));

  it('asks the server for the status filter, and grows the window a page at a time', async () => {
    mount();
    await waitFor(() => expect(mocks.refreshSessions).toHaveBeenCalledTimes(1));
    expect(mocks.refreshSessions).toHaveBeenLastCalledWith({ perPage: 50 });
    await waitFor(() => expect(controls?.sessionsData().total).toBe(579));

    controls!.setStatusFilter('running');
    await waitFor(() =>
      expect(mocks.refreshSessions).toHaveBeenLastCalledWith({ perPage: 50, status: 'running' }),
    );

    controls!.loadMoreSessions();
    await waitFor(() =>
      expect(mocks.refreshSessions).toHaveBeenLastCalledWith({ perPage: 100, status: 'running' }),
    );
  });

  it('runs one refresh at a time, the latest request last', async () => {
    let release: (() => void) | undefined;
    mocks.refreshSessions.mockImplementation(() =>
      Effect.promise(
        () =>
          new Promise<number>(resolve => {
            release = () => resolve(579);
          }),
      ),
    );
    mount();
    await waitFor(() => expect(mocks.refreshSessions).toHaveBeenCalledTimes(1));
    // Two requests while the first is in flight: one more refresh follows,
    // with the parameters of the latest.
    controls!.loadMoreSessions();
    controls!.loadMoreSessions();
    expect(mocks.refreshSessions).toHaveBeenCalledTimes(1);
    release!();
    await waitFor(() => expect(mocks.refreshSessions).toHaveBeenCalledTimes(2));
    expect(mocks.refreshSessions).toHaveBeenLastCalledWith({ perPage: 150 });
    release!();
    await new Promise(resolve => setTimeout(resolve, 25));
    expect(mocks.refreshSessions).toHaveBeenCalledTimes(2);
  });
});
