/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Interactive-Login-Requests M3 auto-mount verification for the WebUI login host.
 *
 * Drives the REAL `useLoginRequests` hook and the REAL `LoginRequiredCard`
 * through a tiny host that mirrors how the task-details route mounts the card:
 *
 *   <Show when={login.hasPending()}>
 *     <LoginRequiredCard vm={login.vm} revision={login.requests} ... />
 *   </Show>
 *
 * It proves the "auto-mount" wiring end to end through the hook: a pending
 * LoginRequest (from the injected fetcher, standing in for
 * `apiClient.listLoginRequests`) auto-mounts the card; Cancel drives the real VM
 * → injected transitioner (→ withdrawn) and the host removes the card; a
 * task-scoped host only surfaces its own task's requests.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { render, screen, cleanup, fireEvent, waitFor } from '@solidjs/testing-library';
import { createSignal, Show, type Accessor } from 'solid-js';

import type { LoginRequest, LoginStatus, TransitionLoginRequest } from '@agent-harbor/rest-client';
import { LoginRequiredCard } from '@agent-harbor/webui-shared/components/task-details/cards/LoginRequiredCard';
import { useLoginRequests } from '../useLoginRequests';

function loginRequest(overrides: Partial<LoginRequest> = {}): LoginRequest {
  return {
    id: 'login-1',
    provider: 'gemini',
    status: 'pending',
    profilePath: '/tmp/profile',
    createdAt: '2026-07-16T10:00:00Z',
    surface: { kind: 'remoteView' },
    links: {
      self: '/api/v1/login-requests/login-1',
      transition: '/api/v1/login-requests/login-1/transition',
    },
    ...overrides,
  };
}

function Host(props: {
  taskId?: Accessor<string | undefined>;
  fetcher: () => Promise<LoginRequest[]>;
  transitioner: (requestId: string, request: TransitionLoginRequest) => Promise<LoginStatus>;
  onReady?: (refresh: () => Promise<void>) => void;
}) {
  const login = useLoginRequests({
    ...(props.taskId ? { taskId: props.taskId } : {}),
    pollMs: 0,
    fetcher: props.fetcher,
    transitioner: props.transitioner,
  });
  props.onReady?.(login.refresh);
  return (
    <Show when={login.hasPending()} fallback={<div data-testid="no-login-card" />}>
      <div data-testid="login-required-host">
        <LoginRequiredCard
          vm={login.vm}
          revision={login.requests}
          onCancelled={() => login.sync()}
          onResolved={() => login.sync()}
        />
      </div>
    </Show>
  );
}

describe('Interactive-Login-Requests M3: WebUI login auto-mount host', () => {
  afterEach(() => cleanup());

  it('auto-mounts the LOGIN REQUIRED card when a request is pending', async () => {
    const fetcher = vi.fn(async () => [loginRequest()]);
    const transitioner = vi.fn(async () => 'withdrawn' as LoginStatus);
    let refresh!: () => Promise<void>;

    render(() => (
      <Host fetcher={fetcher} transitioner={transitioner} onReady={r => (refresh = r)} />
    ));

    await refresh();
    await waitFor(() => expect(screen.queryByTestId('login-required-host')).toBeTruthy());
    expect(screen.getByTestId('login-required-label').textContent).toContain('LOGIN REQUIRED');
    // The live surface iframe is embedded (request-scoped /novnc/ proxy).
    expect((screen.getByTestId('remote-view-iframe') as HTMLIFrameElement).src).toContain(
      '/novnc/login-1/',
    );
  });

  it('Cancel drives the transitioner to withdrawn and removes the card', async () => {
    const fetcher = vi.fn(async () => [loginRequest()]);
    const calls: Array<{ requestId: string; request: TransitionLoginRequest }> = [];
    const transitioner = vi.fn(
      async (requestId: string, request: TransitionLoginRequest): Promise<LoginStatus> => {
        calls.push({ requestId, request });
        return 'withdrawn';
      },
    );
    let refresh!: () => Promise<void>;

    render(() => (
      <Host fetcher={fetcher} transitioner={transitioner} onReady={r => (refresh = r)} />
    ));

    await refresh();
    await waitFor(() => expect(screen.queryByTestId('login-required-cancel')).toBeTruthy());

    fireEvent.click(screen.getByTestId('login-required-cancel'));

    await waitFor(() => expect(calls.length).toBe(1));
    expect(calls[0]).toEqual({ requestId: 'login-1', request: { status: 'withdrawn' } });
    await waitFor(() => expect(screen.queryByTestId('login-required-host')).toBeNull());
  });

  it('a task-scoped host only surfaces its own task requests', async () => {
    const [taskId] = createSignal<string | undefined>('task-A');
    const fetcher = vi.fn(async () => [
      loginRequest({ id: 'other', taskId: 'task-B' }),
      loginRequest({ id: 'mine', taskId: 'task-A' }),
    ]);
    const transitioner = vi.fn(async () => 'withdrawn' as LoginStatus);
    let refresh!: () => Promise<void>;

    render(() => (
      <Host
        taskId={taskId}
        fetcher={fetcher}
        transitioner={transitioner}
        onReady={r => (refresh = r)}
      />
    ));

    await refresh();
    await waitFor(() => expect(screen.queryByTestId('login-required-item')).toBeTruthy());
    const items = screen.getAllByTestId('login-required-item');
    expect(items.length).toBe(1);
    expect(items[0]!.getAttribute('data-request-id')).toBe('mine');
  });
});
