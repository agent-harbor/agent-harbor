/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M5 verification tests for the WebUI sudo-broker approval dialog.
 *
 * These drive the REAL SudoApprovalVM through the REAL SudoApprovalCard
 * component (rendered in jsdom via @solidjs/testing-library) and assert that
 * the user's action produces the correct decision POST against the M6
 * `POST /api/v1/sessions/{id}/sudo-approvals/{rid}/decision` endpoint — exposed
 * through the rest-client's `resolveSudoApproval` wrapper — and that the request
 * is then dismissed.
 *
 * Verification entries (Sudo-Broker.milestones.org → M5):
 *   - e2e_webui_approve_sudo_request
 *   - e2e_webui_deny_sudo_request
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { render, screen, cleanup, fireEvent, waitFor } from '@solidjs/testing-library';

import type {
  ResolveSudoApprovalRequest,
  ResolveSudoApprovalResponse,
  SudoApproval,
} from '@agent-harbor/rest-client';
import { SudoApprovalCard } from '@agent-harbor/webui-shared/components/task-details/cards/SudoApprovalCard';
import { SudoApprovalVM } from '@agent-harbor/webui-shared/viewmodel/sudo-approval-vm';

// A minimal stand-in for the rest-client's resolve endpoint that records each
// decision POST exactly as the api client would send it.
interface RecordedDecision {
  sessionId: string;
  requestId: number;
  request: ResolveSudoApprovalRequest;
}

function makeResolverSpy(resolved = true): {
  calls: RecordedDecision[];
  resolveApproval: (
    sessionId: string,
    requestId: number,
    request: ResolveSudoApprovalRequest,
  ) => Promise<boolean>;
} {
  const calls: RecordedDecision[] = [];
  const resolveApproval = vi.fn(
    async (
      sessionId: string,
      requestId: number,
      request: ResolveSudoApprovalRequest,
    ): Promise<boolean> => {
      calls.push({ sessionId, requestId, request });
      // Mirror the REST contract's ResolveSudoApprovalResponse shape, even
      // though the VM only consumes the boolean `resolved`.
      const response: ResolveSudoApprovalResponse = { id: requestId, resolved };
      return response.resolved;
    },
  );
  return { calls, resolveApproval };
}

function unarmedApproval(overrides: Partial<SudoApproval> = {}): SudoApproval {
  return {
    id: 42,
    sessionId: 'session-1',
    requester: { uid: 1000, gid: 1000 },
    command: 'systemctl restart docker',
    reason: 'docker is dead',
    cwd: '/srv/app',
    runAs: 'root',
    armed: false,
    ...overrides,
  };
}

describe('M5: WebUI sudo approval dialog', () => {
  afterEach(() => cleanup());

  it('e2e_webui_approve_sudo_request: approving posts an Allow decision (with the typed password as transient credential) and dismisses the request', async () => {
    const approval = unarmedApproval();
    const { calls, resolveApproval } = makeResolverSpy(true);

    const vm = new SudoApprovalVM({
      sessionId: 'session-1',
      initialApprovals: [approval],
      resolveApproval,
    });

    render(() => <SudoApprovalCard vm={vm} />);

    // The spec framing is rendered.
    const summary = screen.getByTestId('sudo-approval-summary');
    expect(summary.textContent).toContain('systemctl restart docker');
    expect(summary.textContent).toContain('root');
    expect(summary.textContent).toContain('docker is dead');

    // Unarmed → secure password field is shown and Approve is disabled until typed.
    const passwordField = screen.getByTestId('sudo-approval-password') as HTMLInputElement;
    expect(passwordField.type).toBe('password');
    const approveButton = screen.getByTestId('sudo-approval-approve') as HTMLButtonElement;
    expect(approveButton.disabled).toBe(true);

    // Enter the password and approve.
    fireEvent.input(passwordField, { target: { value: 'hunter2' } });
    expect(approveButton.disabled).toBe(false);
    fireEvent.click(approveButton);

    // A single Allow decision POST carrying the transient credential.
    await waitFor(() => expect(calls.length).toBe(1));
    expect(calls[0]).toEqual({
      sessionId: 'session-1',
      requestId: 42,
      request: { decision: { action: 'allow' }, credential: 'hunter2' },
    });

    // The request is dismissed and its transient password scrubbed from the VM.
    await waitFor(() => expect(vm.hasPending).toBe(false));
    expect(vm.getPassword(42)).toBe('');
    await waitFor(() => expect(screen.queryByTestId('sudo-approval-item')).toBeNull());
  });

  it('e2e_webui_deny_sudo_request: denying posts a Deny decision (no credential) and dismisses the request', async () => {
    // An armed request needs no password — Deny must work regardless.
    const approval = unarmedApproval({ id: 7, armed: true });
    const { calls, resolveApproval } = makeResolverSpy(true);

    const vm = new SudoApprovalVM({
      sessionId: 'session-9',
      initialApprovals: [approval],
      resolveApproval,
    });

    render(() => <SudoApprovalCard vm={vm} />);

    // Armed → no password field.
    expect(screen.queryByTestId('sudo-approval-password')).toBeNull();

    const denyButton = screen.getByTestId('sudo-approval-deny') as HTMLButtonElement;
    expect(denyButton.disabled).toBe(false);
    fireEvent.click(denyButton);

    await waitFor(() => expect(calls.length).toBe(1));
    expect(calls[0]).toEqual({
      sessionId: 'session-9',
      requestId: 7,
      request: { decision: { action: 'deny' } },
    });
    // Deny never carries a credential.
    expect('credential' in calls[0]!.request).toBe(false);

    await waitFor(() => expect(vm.hasPending).toBe(false));
    await waitFor(() => expect(screen.queryByTestId('sudo-approval-item')).toBeNull());
  });

  it('approve-for-session posts an AllowPersist{session} decision', async () => {
    const approval = unarmedApproval({ id: 5, armed: true });
    const { calls, resolveApproval } = makeResolverSpy(true);

    const vm = new SudoApprovalVM({
      sessionId: 'session-1',
      initialApprovals: [approval],
      resolveApproval,
    });

    render(() => <SudoApprovalCard vm={vm} />);

    fireEvent.click(screen.getByTestId('sudo-approval-approve-session'));

    await waitFor(() => expect(calls.length).toBe(1));
    expect(calls[0]!.request).toEqual({
      decision: { action: 'allow-persist', scope: 'session' },
    });
  });

  it('surfaces a resolver failure and preserves the typed password for retry', async () => {
    const approval = unarmedApproval({ id: 3 });
    const resolveApproval = vi.fn(async () => {
      throw new Error('network down');
    });

    const vm = new SudoApprovalVM({
      sessionId: 'session-1',
      initialApprovals: [approval],
      resolveApproval,
    });

    render(() => <SudoApprovalCard vm={vm} />);

    fireEvent.input(screen.getByTestId('sudo-approval-password'), {
      target: { value: 'secret' },
    });
    fireEvent.click(screen.getByTestId('sudo-approval-approve'));

    await waitFor(() =>
      expect(screen.getByTestId('sudo-approval-error').textContent).toContain('network down'),
    );
    // Still pending; password preserved so the user can retry.
    expect(vm.hasPending).toBe(true);
    expect(vm.getPassword(3)).toBe('secret');
  });
});
