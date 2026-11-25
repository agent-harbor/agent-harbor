/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M5 auto-mount verification for the WebUI sudo-broker approval host.
 *
 * Drives the REAL `useSudoApprovals` hook and the REAL `SudoApprovalCard`
 * component (rendered in jsdom via @solidjs/testing-library) through a tiny host
 * component that mirrors how the task-details route mounts the card:
 *
 *   <Show when={sudo.hasPending()}><SudoApprovalCard vm={sudo.vm} /></Show>
 *
 * It proves the deferred M5 "auto-mount" wiring: when `listSudoApprovals`
 * (here, the injected fetcher) returns a pending approval, the host auto-mounts
 * the card; after the user resolves it (driving the real VM → injected
 * resolver), the host removes the card.
 *
 * Verification entry (Sudo-Broker.milestones.org → M5):
 *   - e2e_webui_auto_mount_sudo_card
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { render, screen, cleanup, fireEvent, waitFor } from '@solidjs/testing-library';
import { createSignal, Show, type Accessor } from 'solid-js';

import type { ResolveSudoApprovalRequest, SudoApproval } from '@agent-harbor/rest-client';
import { SudoApprovalCard } from '@agent-harbor/webui-shared/components/task-details/cards/SudoApprovalCard';
import { useSudoApprovals } from '../useSudoApprovals';

function armedApproval(overrides: Partial<SudoApproval> = {}): SudoApproval {
  return {
    id: 11,
    sessionId: 'session-1',
    requester: { uid: 1000, gid: 1000 },
    command: 'systemctl restart docker',
    reason: 'docker is dead',
    cwd: '/srv/app',
    runAs: 'root',
    armed: true,
    ...overrides,
  };
}

/** Host that wires the hook to the card exactly as the task-details route does. */
function Host(props: {
  sessionId: Accessor<string | undefined>;
  fetcher: (sessionId: string) => Promise<SudoApproval[]>;
  resolver: (
    sessionId: string,
    requestId: number,
    request: ResolveSudoApprovalRequest,
  ) => Promise<boolean>;
  onReady?: (refresh: () => Promise<void>) => void;
}) {
  const sudo = useSudoApprovals({
    sessionId: props.sessionId,
    // Disable the timer; the test drives `refresh()` explicitly so the
    // assertions are deterministic (no real setTimeout cadence).
    pollMs: 0,
    fetcher: props.fetcher,
    resolver: props.resolver,
  });
  // Expose the imperative refresh handle for the test.
  props.onReady?.(sudo.refresh);
  return (
    <Show when={sudo.hasPending()} fallback={<div data-testid="no-sudo-card" />}>
      <div data-testid="sudo-approval-host">
        <SudoApprovalCard vm={sudo.vm} onResolved={() => sudo.sync()} />
      </div>
    </Show>
  );
}

describe('M5: WebUI sudo approval auto-mount host', () => {
  afterEach(() => cleanup());

  it('e2e_webui_auto_mount_sudo_card: auto-mounts the card when a request is pending and removes it after resolve', async () => {
    const [sessionId] = createSignal<string | undefined>('session-1');

    // The fetcher returns one pending request on the first poll, then empty
    // once it has been resolved (the broker drops it from `list_pending`).
    let resolved = false;
    const fetcher = vi.fn(async (_sessionId: string): Promise<SudoApproval[]> => {
      return resolved ? [] : [armedApproval()];
    });

    const calls: Array<{
      sessionId: string;
      requestId: number;
      request: ResolveSudoApprovalRequest;
    }> = [];
    const resolver = vi.fn(
      async (
        sId: string,
        requestId: number,
        request: ResolveSudoApprovalRequest,
      ): Promise<boolean> => {
        calls.push({ sessionId: sId, requestId, request });
        resolved = true;
        return true;
      },
    );

    let refresh: (() => Promise<void>) | undefined;
    render(() => (
      <Host
        sessionId={sessionId}
        fetcher={fetcher}
        resolver={resolver}
        onReady={r => {
          refresh = r;
        }}
      />
    ));

    // Initially nothing is mounted (onMount fires an async refresh).
    // After the first fetch resolves, the card auto-mounts.
    await waitFor(() => {
      expect(screen.queryByTestId('sudo-approval-host')).not.toBeNull();
    });
    expect(fetcher).toHaveBeenCalled();
    const summary = screen.getByTestId('sudo-approval-summary');
    expect(summary.textContent).toContain('systemctl restart docker');
    expect(summary.textContent).toContain('root');

    // Approve the request (armed → no password needed). This drives the real
    // VM → injected resolver.
    fireEvent.click(screen.getByTestId('sudo-approval-approve'));

    await waitFor(() => expect(calls.length).toBe(1));
    expect(calls[0]).toEqual({
      sessionId: 'session-1',
      requestId: 11,
      request: { decision: { action: 'allow' } },
    });

    // The card is removed once the request is resolved (VM dismissed it).
    await waitFor(() => {
      expect(screen.queryByTestId('sudo-approval-host')).toBeNull();
      expect(screen.queryByTestId('no-sudo-card')).not.toBeNull();
    });

    // A subsequent poll (now returning empty) keeps the card unmounted.
    await refresh?.();
    expect(screen.queryByTestId('sudo-approval-host')).toBeNull();
  });

  it('does not mount the card when there are no pending requests', async () => {
    const [sessionId] = createSignal<string | undefined>('session-1');
    const fetcher = vi.fn(async (): Promise<SudoApproval[]> => []);
    const resolver = vi.fn(async () => true);

    render(() => <Host sessionId={sessionId} fetcher={fetcher} resolver={resolver} />);

    await waitFor(() => expect(fetcher).toHaveBeenCalled());
    expect(screen.queryByTestId('sudo-approval-host')).toBeNull();
    expect(screen.queryByTestId('no-sudo-card')).not.toBeNull();
  });
});
