/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Interactive-Login-Requests M3 acceptance tests for the WebUI blocked-bucket
 * "LOGIN REQUIRED" card.
 *
 * These drive the REAL LoginRequestVM through the REAL LoginRequiredCard
 * component (rendered in jsdom via @solidjs/testing-library) and assert the M3
 * verification behaviors, mocking only the REST boundary (the injected fetcher /
 * transitioner that stand in for `apiClient.listLoginRequests` /
 * `apiClient.transitionLoginRequest`):
 *
 *   - e2e_login_required_card_appears_in_blocked_bucket
 *   - e2e_login_card_embeds_live_surface
 *   - e2e_login_card_shows_explicit_success_state_on_completion
 *   - e2e_login_card_cancel_withdraws_request
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { render, screen, cleanup, fireEvent, waitFor, within } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';

import type { LoginRequest, LoginStatus, TransitionLoginRequest } from '@agent-harbor/rest-client';
import { LoginRequiredCard } from '@agent-harbor/webui-shared/components/task-details/cards/LoginRequiredCard';
import { LoginRequestVM } from '@agent-harbor/webui-shared/viewmodel/login-request-vm';

function loginRequest(overrides: Partial<LoginRequest> = {}): LoginRequest {
  return {
    id: 'login-req-1',
    provider: 'gemini',
    status: 'pending',
    profilePath: '/home/user/.ah/profiles/gemini',
    createdAt: '2026-07-16T10:00:00Z',
    surface: { kind: 'remoteView' },
    links: {
      self: '/api/v1/login-requests/login-req-1',
      transition: '/api/v1/login-requests/login-req-1/transition',
    },
    ...overrides,
  };
}

interface RecordedTransition {
  requestId: string;
  request: TransitionLoginRequest;
}

function makeTransitionerSpy(resultStatus: LoginStatus = 'withdrawn'): {
  calls: RecordedTransition[];
  transitionRequest: (requestId: string, request: TransitionLoginRequest) => Promise<LoginStatus>;
} {
  const calls: RecordedTransition[] = [];
  const transitionRequest = vi.fn(
    async (requestId: string, request: TransitionLoginRequest): Promise<LoginStatus> => {
      calls.push({ requestId, request });
      return resultStatus;
    },
  );
  return { calls, transitionRequest };
}

describe('Interactive-Login-Requests M3: LOGIN REQUIRED card', () => {
  afterEach(() => cleanup());

  it('e2e_login_required_card_appears_in_blocked_bucket: a pending LoginRequest surfaces as a LOGIN REQUIRED card sorted ahead of a later request', () => {
    // Two requests: one pending login and (proxying an "async feedback" style
    // item) a completed one; the VM sorts pending ahead of non-pending.
    const vm = new LoginRequestVM({
      initialRequests: [
        loginRequest({ id: 'done-1', provider: 'chatgpt', status: 'completed' }),
        loginRequest({ id: 'pending-1', provider: 'gemini', status: 'pending' }),
      ],
    });

    render(() => <LoginRequiredCard vm={vm} />);

    const items = screen.getAllByTestId('login-required-item');
    expect(items.length).toBe(2);
    // Pending is sorted ahead.
    expect(items[0]!.getAttribute('data-request-id')).toBe('pending-1');
    expect(items[0]!.getAttribute('data-status')).toBe('pending');

    // The blocked-bucket LOGIN REQUIRED label + blocked banner are present.
    const label = within(items[0]!).getByTestId('login-required-label');
    expect(label.textContent).toContain('LOGIN REQUIRED');
    expect(within(items[0]!).getByTestId('login-required-blocked-banner')).toBeTruthy();
    expect(within(items[0]!).getByTestId('login-required-provider').textContent).toContain(
      'gemini',
    );
  });

  it('e2e_login_card_embeds_live_surface: the card body embeds the request-scoped noVNC iframe, not a static placeholder', () => {
    const vm = new LoginRequestVM({
      initialRequests: [loginRequest({ id: 'req-vnc', status: 'pending' })],
    });

    render(() => <LoginRequiredCard vm={vm} />);

    // The live surface region is present, and it embeds the RemoteViewPanel's
    // noVNC iframe pointed at the request-scoped /novnc/{id}/ proxy — NOT the
    // "No active remote-view session" placeholder.
    expect(screen.getByTestId('login-required-surface')).toBeTruthy();
    const iframe = screen.getByTestId('remote-view-iframe') as HTMLIFrameElement;
    expect(iframe).toBeTruthy();
    expect(iframe.getAttribute('src')).toContain('/novnc/req-vnc/');
    expect(screen.queryByTestId('remote-view-placeholder')).toBeNull();
  });

  it('e2e_login_card_shows_explicit_success_state_on_completion: on Completed the card renders an explicit ✓ success state in place, never collapsing to an empty "no active session" state', async () => {
    // Start pending (surface embedded), then the backend advances to completed
    // (simulating the poll picking up the terminal status). A reactive `revision`
    // signal stands in for the host hook's poll-driven `requests()` accessor, so
    // the card re-reads and swaps to the ✓ state IN PLACE with no re-mount.
    const req = loginRequest({ id: 'req-ok', provider: 'gemini', status: 'pending' });
    const vm = new LoginRequestVM({ initialRequests: [req] });
    const [revision, setRevision] = createSignal(0);

    render(() => <LoginRequiredCard vm={vm} revision={revision} />);

    // Baseline: surface is embedded while pending.
    expect(screen.getByTestId('remote-view-iframe')).toBeTruthy();
    expect(screen.queryByTestId('login-required-success')).toBeNull();

    // Backend advances the request to completed (the ✓ path — after the
    // automation-profile re-verify). The poll updates the VM and bumps revision.
    vm.setRequests([{ ...req, status: 'completed' }]);
    setRevision(r => r + 1);

    // The explicit success confirmation is shown IN PLACE on the same card.
    const success = await screen.findByTestId('login-required-success');
    expect(success.textContent).toContain('Signed in to gemini');
    expect(success.textContent).toContain('login complete');

    // Regression: it must NOT collapse to a bare "no active remote-view session"
    // empty state — the surface iframe / placeholder are both gone, replaced by
    // the success confirmation on the same card.
    expect(screen.queryByTestId('remote-view-iframe')).toBeNull();
    expect(screen.queryByTestId('remote-view-placeholder')).toBeNull();
    expect(screen.queryByTestId('login-required-empty')).toBeNull();
    // The card itself is still present (in place), not torn down.
    expect(screen.getByTestId('login-required-item')).toBeTruthy();
  });

  it('e2e_login_card_cancel_withdraws_request: Cancel transitions the request to Withdrawn and removes the card', async () => {
    const { calls, transitionRequest } = makeTransitionerSpy('withdrawn');

    const vm = new LoginRequestVM({
      initialRequests: [loginRequest({ id: 'req-cancel', status: 'pending' })],
      transitionRequest,
    });

    const onCancelled = vi.fn();
    render(() => <LoginRequiredCard vm={vm} onCancelled={onCancelled} />);

    const cancelBtn = screen.getByTestId('login-required-cancel') as HTMLButtonElement;
    expect(cancelBtn.disabled).toBe(false);
    fireEvent.click(cancelBtn);

    await waitFor(() => expect(calls.length).toBe(1));
    expect(calls[0]).toEqual({
      requestId: 'req-cancel',
      request: { status: 'withdrawn' },
    });

    // The card is dismissed once withdrawn (surface torn down backend-side).
    await waitFor(() => expect(screen.queryByTestId('login-required-item')).toBeNull());
    expect(onCancelled).toHaveBeenCalledWith('req-cancel');
    expect(vm.hasPending).toBe(false);
  });

  it('keeps the card pending with an inline carry error (never a silent teardown)', () => {
    const vm = new LoginRequestVM({
      initialRequests: [
        loginRequest({
          id: 'req-carry-fail',
          status: 'pending',
          error: 'automation profile still reports not_authenticated',
        }),
      ],
    });

    render(() => <LoginRequiredCard vm={vm} />);

    // Inline error is surfaced, the surface stays embedded, the card stays.
    expect(screen.getByTestId('login-required-error').textContent).toContain('not_authenticated');
    expect(screen.getByTestId('remote-view-iframe')).toBeTruthy();
    expect(screen.queryByTestId('login-required-success')).toBeNull();
    expect(vm.isPending('req-carry-fail')).toBe(true);
  });
});
