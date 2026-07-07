/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Interactive-Login-Requests M3 — WebUI Inbox login card + live surface embed.
 */

import { describe, expect, it } from 'vitest';

import {
  blockedCardPriority,
  buildLoginRequiredCard,
  isLoginRequiredEvent,
  loginCardCancelAction,
  loginSurfaceEmbedUrl,
  resolveLoginCard,
  type LoginRequiredCard,
} from './login-request-card-vm.js';
import {
  bucketForSession,
  type ActiveTasksAccordionSessionInput,
} from './active-tasks-accordion-vm.js';
import type { SessionEvent } from '../api.js';

function loginRequiredEvent(
  requestId: string,
  provider: string,
  surface: 'remote_view' | 'local_desktop' = 'remote_view',
  ts = '2026-07-07T10:00:00.000Z',
): SessionEvent {
  return {
    type: 'login_required',
    requestId,
    provider,
    surface,
    ts,
  } as unknown as SessionEvent;
}

function feedbackRequestEvent(ts = '2026-07-07T10:01:00.000Z'): SessionEvent {
  return { type: 'feedback_request', ts } as unknown as SessionEvent;
}

describe('login-request card viewmodel (M3)', () => {
  it('e2e_login_required_card_appears_in_blocked_bucket', () => {
    // A login_required event buckets a session into `blocked`...
    const session: ActiveTasksAccordionSessionInput = {
      sessionId: 's1',
      status: 'running',
      events: [loginRequiredEvent('42', 'chatgpt')],
    };
    expect(bucketForSession(session)).toBe('blocked');

    // ...and the derived card is a blocked LOGIN REQUIRED card, sorted AHEAD of
    // async feedback requests.
    const card = buildLoginRequiredCard(loginRequiredEvent('42', 'chatgpt'));
    expect(card).toBeDefined();
    expect(card?.bucket).toBe('blocked');
    expect(card?.kind).toBe('login_required');
    expect(card?.title).toBe('LOGIN REQUIRED — chatgpt');
    expect(card?.visualTreatment.pulsing).toBe(true);

    // login_required sorts ahead of feedback_request / agent_question.
    expect(blockedCardPriority('login_required')).toBeLessThan(
      blockedCardPriority('agent_question'),
    );
    expect(blockedCardPriority('agent_question')).toBeLessThan(
      blockedCardPriority('feedback_request'),
    );

    // A mixed blocked bucket orders the login card first.
    const events = [feedbackRequestEvent(), loginRequiredEvent('42', 'chatgpt')];
    const ordered = [...events].sort(
      (a, b) =>
        blockedCardPriority((a as unknown as Record<string, string>).type) -
        blockedCardPriority((b as unknown as Record<string, string>).type),
    );
    expect((ordered[0] as unknown as Record<string, string>).type).toBe('login_required');
  });

  it('e2e_login_card_embeds_live_surface', () => {
    // A RemoteView surface embeds the request-scoped /novnc/<id>/ iframe.
    const remote = buildLoginRequiredCard(
      loginRequiredEvent('req-77', 'gemini', 'remote_view'),
    ) as LoginRequiredCard;
    expect(remote.surfaceKind).toBe('remote_view');
    expect(remote.windowHandoff).toBe(false);
    expect(remote.embedUrl).toBe(loginSurfaceEmbedUrl('req-77'));
    // The embed URL is same-origin (relative) and scoped to the request id.
    expect(remote.embedUrl?.startsWith('/novnc/req-77/')).toBe(true);
    expect(remote.embedUrl).toContain('path=novnc/req-77/websockify');

    // A LocalDesktop surface is a top-level window handoff, not an iframe embed.
    const local = buildLoginRequiredCard(
      loginRequiredEvent('req-88', 'chatgpt', 'local_desktop'),
    ) as LoginRequiredCard;
    expect(local.surfaceKind).toBe('local_desktop');
    expect(local.windowHandoff).toBe(true);
    expect(local.embedUrl).toBeUndefined();
  });

  it('e2e_login_card_cancel_withdraws_request', () => {
    const card = buildLoginRequiredCard(
      loginRequiredEvent('req-99', 'chatgpt'),
    ) as LoginRequiredCard;

    // Cancel issues the withdraw transition against the request id.
    const action = loginCardCancelAction(card);
    expect(action.method).toBe('POST');
    expect(action.path).toBe('/api/v1/login-requests/req-99/withdraw');

    // Once withdrawn (a terminal transition), the card resolves and drops out
    // of the blocked bucket so the modal advances.
    expect(card.resolved).toBe(false);
    const resolved = resolveLoginCard(card, 'withdrawn');
    expect(resolved.resolved).toBe(true);
  });

  it('ignores non-login events and login events without a request id', () => {
    expect(isLoginRequiredEvent(feedbackRequestEvent())).toBe(false);
    expect(buildLoginRequiredCard(feedbackRequestEvent())).toBeUndefined();
    const noId = { type: 'login_required', provider: 'chatgpt' } as unknown as SessionEvent;
    expect(buildLoginRequiredCard(noId)).toBeUndefined();
  });
});
