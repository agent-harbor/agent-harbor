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
  formatHandoffDuration,
  handoffResponseBody,
  handoffTimings,
  handoffViewUrl,
  isBrowserHandoff,
  isFinishedBrowserHandoff,
  RECENT_HANDOFFS_MAX,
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

describe('handoff timings (BRW-AREQ2 measurements)', () => {
  const raised = '2026-11-14T10:00:00Z';
  const timing = (rows: ReturnType<typeof handoffTimings>, key: string) =>
    rows.find(row => row.key === key)?.value;

  it('formats durations in seconds, minutes and hours', () => {
    expect(formatHandoffDuration(0)).toBe('0 s');
    expect(formatHandoffDuration(45.4)).toBe('45 s');
    expect(formatHandoffDuration(60)).toBe('1 min');
    expect(formatHandoffDuration(185)).toBe('3 min 5 s');
    expect(formatHandoffDuration(7200)).toBe('2 h');
    expect(formatHandoffDuration(7800)).toBe('2 h 10 min');
    expect(formatHandoffDuration(-5)).toBe('0 s');
  });

  it('counts the wait of a request nobody has taken', () => {
    const rows = handoffTimings({ challenge_raised_at: raised }, new Date('2026-11-14T10:02:05Z'));
    expect(rows.map(row => row.key)).toEqual(['requested']);
    expect(timing(rows, 'requested')).toContain('waiting 2 min 5 s');
  });

  it("prefers the recorded durations and counts the person's time so far", () => {
    const rows = handoffTimings(
      {
        challenge_raised_at: raised,
        taken_over_at: '2026-11-14T10:00:30Z',
        takeover_via: 'response',
        challenge_to_takeover_secs: 31,
      },
      new Date('2026-11-14T10:01:30Z'),
    );
    expect(timing(rows, 'taken_over')).toBe('after 31 s (answered without the view)');
    expect(timing(rows, 'person')).toBe('1 min so far');
    expect(timing(rows, 'requested')).not.toContain('waiting');
  });

  it('says how a finished handoff ended and whether the flow completed', () => {
    const rows = handoffTimings(
      {
        challenge_raised_at: raised,
        finished_at: '2026-11-14T10:10:00Z',
        outcome: 'timeout',
        completed: false,
      },
      new Date('2026-11-14T11:00:00Z'),
    );
    expect(rows.map(row => row.key)).toEqual(['requested', 'finished']);
    expect(timing(rows, 'finished')).toBe('Expired after 10 min · flow not completed');
    expect(handoffTimings(undefined, new Date())).toEqual([]);
  });

  it('keeps the newest finished handoffs of the last day, at most a few', () => {
    const finished = (id: string, at: string) =>
      notification({
        id,
        state: 'completed',
        created_at: at,
        payload: {
          title: id,
          extras: {
            answer_by: 'person',
            handoff: { challenge_raised_at: at, finished_at: at, outcome: 'done' },
          },
        },
      });
    const rows = Array.from({ length: RECENT_HANDOFFS_MAX + 2 }, (_, i) =>
      finished(`f${i}`, `2026-11-14T1${i}:00:00Z`),
    );
    rows.push(finished('old', '2026-11-12T10:00:00Z'));
    rows.push(notification({ id: 'open' }));
    expect(isFinishedBrowserHandoff(rows[0]!)).toBe(true);
    expect(isFinishedBrowserHandoff(notification({ id: 'open' }))).toBe(false);
    const vm = new BrowserHandoffVM();
    vm.setNotifications([...rows, rows[0]!], new Date('2026-11-14T20:00:00Z'));
    expect(vm.handoffs.map(h => h.id)).toEqual(['open']);
    expect(vm.recent.map(h => h.id)).toEqual(['f6', 'f5', 'f4', 'f3', 'f2']);
  });
});
