/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * BrowserHandoffVM (specs/Browser-Automation/Browser-Command.md § "Handing the
 * page to a person"): which notifications are pending handoffs, that the live
 * page is always the daemon's proxied view and never the raw loopback URL, and
 * what the person's answers send.
 */

import { describe, expect, it, vi } from 'vitest';

import {
  BrowserHandoffVM,
  handoffResponseBody,
  handoffViewUrl,
  isBrowserHandoff,
  type RoutedNotification,
} from './browser-handoff-vm.js';

const SECRET_VIEW =
  'http://127.0.0.1:45678/handoff/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899';

function notification(patch: Partial<RoutedNotification> = {}): RoutedNotification {
  return {
    id: patch.id ?? '0192f3a4-0000-7000-8000-000000000001',
    kind: patch.kind ?? 'AutomationCaptcha',
    state: patch.state ?? 'awaiting_response',
    created_at: patch.created_at ?? '2026-11-14T10:00:00Z',
    payload: patch.payload ?? {
      title: 'Bot check',
      extras: {
        answer_by: 'person',
        visual_handoff_url: SECRET_VIEW,
        handoff: { site: 'shop.example.test', profile: 'acme' },
      },
    },
  };
}

describe('isBrowserHandoff', () => {
  it('accepts a person-answered handoff of each automation kind', () => {
    for (const kind of [
      'AutomationCaptcha',
      'AutomationTwoFactor',
      'AutomationLoginExpired',
      'AutomationAttention',
    ]) {
      expect(isBrowserHandoff(notification({ kind })), kind).toBe(true);
    }
  });

  it('refuses other kinds and notifications any recipient may answer', () => {
    expect(isBrowserHandoff(notification({ kind: 'SessionFinished' }))).toBe(false);
    expect(
      isBrowserHandoff(
        notification({ payload: { title: 'x', extras: { attention_kind: 'captcha' } } }),
      ),
    ).toBe(false);
    expect(isBrowserHandoff(notification({ payload: { title: 'x', extras: null } }))).toBe(false);
  });

  it('hides terminal states and keeps the open ones', () => {
    for (const state of ['completed', 'failed', 'expired', 'retracted']) {
      expect(isBrowserHandoff(notification({ state })), state).toBe(false);
    }
    for (const state of ['pending', 'routing', 'delivering', 'awaiting_response']) {
      expect(isBrowserHandoff(notification({ state })), state).toBe(true);
    }
  });
});

describe('handoffViewUrl', () => {
  it('is the daemon-proxied view of the request, never the loopback URL', () => {
    const row = notification();
    const url = handoffViewUrl(row.id);
    expect(url).toBe(`/api/v1/notifications/${row.id}/remote-view`);
    expect(url).not.toContain('127.0.0.1');
    expect(url).not.toContain('/handoff/');
  });

  it('encodes the id as one path segment', () => {
    expect(handoffViewUrl('a/../b')).toBe('/api/v1/notifications/a%2F..%2Fb/remote-view');
  });
});

describe('BrowserHandoffVM', () => {
  it('keeps only pending handoffs, newest first', async () => {
    const vm = new BrowserHandoffVM({
      fetchNotifications: async () => [
        notification({ id: 'old', created_at: '2026-11-14T09:00:00Z' }),
        notification({ id: 'done', state: 'completed' }),
        notification({ id: 'other', kind: 'SessionFinished' }),
        notification({ id: 'new', created_at: '2026-11-14T11:00:00Z' }),
      ],
    });
    await vm.refresh();
    expect(vm.handoffs.map(h => h.id)).toEqual(['new', 'old']);
    expect(vm.hasPending).toBe(true);
  });

  it('posts a selection of done or decline and drops the answered handoff', async () => {
    const respond = vi.fn(async () => undefined);
    const vm = new BrowserHandoffVM({ respond });
    vm.setNotifications([notification({ id: 'a' }), notification({ id: 'b' })]);
    expect(await vm.answer('a', 'done')).toBe(true);
    expect(await vm.answer('b', 'decline')).toBe(true);
    expect(respond.mock.calls).toEqual([
      ['a', { kind: 'selection', choice_id: 'done' }],
      ['b', { kind: 'selection', choice_id: 'decline' }],
    ]);
    expect(vm.handoffs).toEqual([]);
    expect(handoffResponseBody('done')).toEqual({ kind: 'selection', choice_id: 'done' });
  });

  it('keeps a refused (403) handoff open with an error the person can act on', async () => {
    const vm = new BrowserHandoffVM({
      respond: async () => {
        throw Object.assign(new Error('Forbidden'), { status: 403 });
      },
    });
    vm.setNotifications([notification({ id: 'a' })]);
    expect(await vm.answer('a', 'done')).toBe(false);
    expect(vm.getState('a')).toBe('error');
    expect(vm.getError('a')).toMatch(/refused/);
    expect(vm.handoffs.map(h => h.id)).toEqual(['a']);
  });

  it('reports another failure with its message', async () => {
    const vm = new BrowserHandoffVM({
      respond: async () => {
        throw new Error('network down');
      },
    });
    vm.setNotifications([notification({ id: 'a' })]);
    await vm.answer('a', 'decline');
    expect(vm.getError('a')).toBe('Could not send the answer: network down');
  });

  it('forgets the state of a handoff that left the set', async () => {
    const vm = new BrowserHandoffVM({
      respond: async () => {
        throw Object.assign(new Error('Forbidden'), { status: 403 });
      },
    });
    vm.setNotifications([notification({ id: 'a' })]);
    await vm.answer('a', 'done');
    vm.setNotifications([]);
    expect(vm.getState('a')).toBe('idle');
    expect(vm.getError('a')).toBeUndefined();
  });
});
