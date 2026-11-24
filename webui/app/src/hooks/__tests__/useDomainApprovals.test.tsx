/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * EG1 auto-mount verification for the WebUI egress (domain) broker approval host.
 *
 * Drives the REAL `useDomainApprovals` hook and the REAL `DomainApprovalCard`
 * component (rendered in jsdom via @solidjs/testing-library) through a tiny host
 * component that mirrors how the task-details route mounts the card:
 *
 *   <Show when={domain.hasPending()}><DomainApprovalCard vm={domain.vm} /></Show>
 *
 * It proves the "auto-mount" wiring: when `listDomainApprovals` (here, the
 * injected fetcher) returns a pending approval, the host auto-mounts the card;
 * after the user resolves it (driving the real VM → injected resolver), the host
 * removes the card.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { render, screen, cleanup, fireEvent, waitFor } from '@solidjs/testing-library';
import { createSignal, Show, type Accessor } from 'solid-js';

import type { DomainApproval, ResolveDomainApprovalRequest } from '@agent-harbor/rest-client';
import { DomainApprovalCard } from '@agent-harbor/webui-shared/components/task-details/cards/DomainApprovalCard';
import { useDomainApprovals } from '../useDomainApprovals';

function approval(overrides: Partial<DomainApproval> = {}): DomainApproval {
  return {
    id: 11,
    sessionId: 'session-1',
    requester: { uid: 1000, gid: 1000 },
    host: 'api.example.com',
    reason: 'fetch the SDK',
    cwd: '/srv/app',
    ...overrides,
  };
}

/** Host that wires the hook to the card exactly as the task-details route does. */
function Host(props: {
  sessionId: Accessor<string | undefined>;
  fetcher: (sessionId: string) => Promise<DomainApproval[]>;
  resolver: (
    sessionId: string,
    requestId: number,
    request: ResolveDomainApprovalRequest,
  ) => Promise<boolean>;
  onReady?: (refresh: () => Promise<void>) => void;
}) {
  const domain = useDomainApprovals({
    sessionId: props.sessionId,
    pollMs: 0,
    fetcher: props.fetcher,
    resolver: props.resolver,
  });
  props.onReady?.(domain.refresh);
  return (
    <Show when={domain.hasPending()} fallback={<div data-testid="no-domain-card" />}>
      <div data-testid="domain-approval-host">
        <DomainApprovalCard vm={domain.vm} onResolved={() => domain.sync()} />
      </div>
    </Show>
  );
}

describe('EG1: WebUI domain approval auto-mount host', () => {
  afterEach(() => cleanup());

  it('auto-mounts the card when a request is pending and removes it after resolve', async () => {
    const [sessionId] = createSignal<string | undefined>('session-1');

    let resolved = false;
    const fetcher = vi.fn(async (_sessionId: string): Promise<DomainApproval[]> => {
      return resolved ? [] : [approval()];
    });

    const calls: Array<{
      sessionId: string;
      requestId: number;
      request: ResolveDomainApprovalRequest;
    }> = [];
    const resolver = vi.fn(
      async (
        sId: string,
        requestId: number,
        request: ResolveDomainApprovalRequest,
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

    await waitFor(() => {
      expect(screen.queryByTestId('domain-approval-host')).not.toBeNull();
    });
    expect(fetcher).toHaveBeenCalled();
    const summary = screen.getByTestId('domain-approval-summary');
    expect(summary.textContent).toContain('api.example.com');

    fireEvent.click(screen.getByTestId('domain-approval-approve'));

    await waitFor(() => expect(calls.length).toBe(1));
    expect(calls[0]).toEqual({
      sessionId: 'session-1',
      requestId: 11,
      request: { decision: { action: 'allow' } },
    });

    await waitFor(() => {
      expect(screen.queryByTestId('domain-approval-host')).toBeNull();
      expect(screen.queryByTestId('no-domain-card')).not.toBeNull();
    });

    await refresh?.();
    expect(screen.queryByTestId('domain-approval-host')).toBeNull();
  });

  it('does not mount the card when there are no pending requests', async () => {
    const [sessionId] = createSignal<string | undefined>('session-1');
    const fetcher = vi.fn(async (): Promise<DomainApproval[]> => []);
    const resolver = vi.fn(async () => true);

    render(() => <Host sessionId={sessionId} fetcher={fetcher} resolver={resolver} />);

    await waitFor(() => expect(fetcher).toHaveBeenCalled());
    expect(screen.queryByTestId('domain-approval-host')).toBeNull();
    expect(screen.queryByTestId('no-domain-card')).not.toBeNull();
  });
});
