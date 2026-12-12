/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * OS notifications for inbox items awaiting input (DAPP-AREQ3 item 4). The
 * module is pure apart from its injected fetch and timers; the fetch here is
 * a stub that answers the inbox bodies the test scripts, because the real
 * inbox needs a daemon (its relay of a hub's items is tested in Rust).
 */

import { test, expect } from '@playwright/test';
import {
  AWAITING_INPUT_KINDS,
  InboxNotifier,
  inboxItemRoute,
  inboxNotification,
  parseAwaitingInputItems,
  type InboxNotificationItem,
} from '../inbox-notifications';

function item(id: string, kind: string, extra: Record<string, unknown> = {}) {
  return {
    id,
    kind,
    session: { id: `s-${id}`, title: `Session ${id}`, agent: 'Claude' },
    ...extra,
  };
}

/** Let the poll that `start()` begins finish. */
const settle = () => new Promise(resolve => setImmediate(resolve));

/** A notifier over scripted inbox bodies, with timers that never fire on their own. */
function harness(bodies: unknown[]) {
  const notified: InboxNotificationItem[] = [];
  const urls: string[] = [];
  let next = 0;
  const notifier = new InboxNotifier(entry => notified.push(entry), {
    fetchImpl: (async (url: string) => {
      urls.push(url);
      const body = bodies[Math.min(next++, bodies.length - 1)];
      if (body instanceof Error) throw body;
      return { ok: true, status: 200, json: async () => body } as Response;
    }) as unknown as typeof fetch,
    setTimeoutImpl: (() => 1) as unknown as typeof setTimeout,
    clearTimeoutImpl: (() => undefined) as unknown as typeof clearTimeout,
    logger: { warn: () => undefined },
  });
  return { notifier, notified, urls };
}

test.describe('inbox notifications', () => {
  test('questions, permission gates, login requests, ended turns and security gates notify', () => {
    expect([...AWAITING_INPUT_KINDS].sort()).toEqual([
      'approval_request',
      'blocked_question',
      'ended_turn',
      'login_request',
      'permission_gate',
      'security_approval',
    ]);
    const parsed = parseAwaitingInputItems({
      items: [
        item('a', 'blocked_question'),
        item('b', 'ended_turn'),
        item('c', 'async_feedback'),
        item('d', 'permission_gate'),
        item('e', 'login_request'),
        item('f', 'approval_request'),
      ],
    });
    expect(parsed.map(entry => entry.id)).toEqual(['a', 'b', 'd', 'e', 'f']);
  });

  test('malformed items and bodies are skipped', () => {
    expect(parseAwaitingInputItems(null)).toEqual([]);
    expect(parseAwaitingInputItems({ items: 'x' })).toEqual([]);
    expect(
      parseAwaitingInputItems({
        items: [null, { id: 1, kind: 'blocked_question' }, { id: 'x', kind: 'blocked_question' }],
      }),
    ).toEqual([]);
  });

  test('the notification names the session and its server, bounded to one line', () => {
    const [entry] = parseAwaitingInputItems({
      items: [
        item('a', 'blocked_question', {
          server: 'macbook-2012',
          session: { id: 's/1', title: `line one\nline two ${'x'.repeat(300)}`, agent: 'Claude' },
        }),
      ],
    });
    const shown = inboxNotification(entry);
    expect(shown.title).toBe('A session is waiting for your answer');
    expect(shown.body.startsWith('line one line two')).toBe(true);
    expect(shown.body.endsWith(' (on macbook-2012)')).toBe(true);
    expect(shown.body).not.toContain('\n');
    expect(inboxItemRoute(entry)).toBe('/tasks/s%2F1');
  });

  test('an approval request says a session needs approval', () => {
    const [entry] = parseAwaitingInputItems({ items: [item('a', 'approval_request')] });
    expect(inboxNotification(entry).title).toBe('A session needs your approval');
  });

  test('items waiting at start are the baseline; each later one notifies once', async () => {
    const { notifier, notified, urls } = harness([
      { items: [item('old', 'blocked_question')] },
      { items: [item('old', 'blocked_question'), item('new', 'login_request')] },
      { items: [item('old', 'blocked_question'), item('new', 'login_request')] },
    ]);
    notifier.start('http://127.0.0.1:3001/');
    await settle();
    expect(notified).toEqual([]);
    await notifier.poll();
    expect(notified.map(entry => entry.id)).toEqual(['new']);
    await notifier.poll();
    expect(notified.map(entry => entry.id)).toEqual(['new']);
    expect(urls[0]).toBe('http://127.0.0.1:3001/api/v1/inbox');
    notifier.stop();
  });

  test('a failed poll and a restart on the same daemon do not notify again', async () => {
    const { notifier, notified } = harness([
      { items: [] },
      { items: [item('q', 'blocked_question')] },
      new Error('daemon restarting'),
      { items: [item('q', 'blocked_question')] },
    ]);
    notifier.start('http://127.0.0.1:3001');
    await settle();
    await notifier.poll();
    await notifier.poll();
    notifier.stop();
    notifier.start('http://127.0.0.1:3001');
    await settle();
    expect(notified.map(entry => entry.id)).toEqual(['q']);
  });

  test('an item that drops out and returns does not notify again', async () => {
    const { notifier, notified } = harness([
      { items: [] },
      { items: [item('q', 'blocked_question')] },
      { items: [] },
      { items: [item('q', 'blocked_question')] },
    ]);
    notifier.start('http://127.0.0.1:3001');
    await settle();
    for (let i = 0; i < 3; i++) await notifier.poll();
    expect(notified.map(entry => entry.id)).toEqual(['q']);
  });

  test('the same id on another server is another item', async () => {
    const { notifier, notified } = harness([
      { items: [item('q', 'blocked_question')] },
      { items: [item('q', 'blocked_question'), item('q', 'blocked_question', { server: 'hub' })] },
    ]);
    notifier.start('http://127.0.0.1:3001');
    await settle();
    await notifier.poll();
    expect(notified.map(entry => entry.key)).toEqual(['hub|q']);
  });
});
