/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Unit tests of the inbox view model (Inbox Prioritization M5). Time is the
 * shared Clock service's TestClock, read through the navigator's injected
 * `now()` and moved with `advanceTime`; the server responses are built in
 * the shape `GET /api/v1/inbox` serves. Nothing else is stood in for.
 *
 * @tag inbox-prioritization
 * @spec specs/Inbox-Prioritization.md#stability
 */

import { Effect } from 'effect';
import { beforeEach, describe, expect, it } from 'vitest';

import type { InboxItem, InboxResponse, SessionPriority } from '@agent-harbor/rest-client';
import { TestClockImpl, advanceTime, resetTestTime } from '../services/clock.js';
import {
  InboxNavigator,
  liveExplanation,
  priorityChip,
  sortByInbox,
  warmthChip,
  inboxSessionLabel,
  inboxSessionTitle,
  inboxItemExplanation,
  inboxItemKey,
  inboxItemTitle,
  type InboxSession,
} from './inbox-vm.js';

/** The server's clock is 5 s ahead of this one in every case. */
const SERVER_AHEAD_MS = 5_000;
const T0 = Date.parse('2026-11-04T21:00:00Z');

const now = () => Effect.runSync(TestClockImpl.now);
const iso = (ms: number) => new Date(ms).toISOString();

function item(
  session: string,
  position: number,
  patch: Partial<InboxItem> = {},
  priority: SessionPriority = 'normal',
): InboxItem {
  return {
    id: `${session}@1`,
    kind: 'ended_turn',
    session: { id: session, agent: 'Claude', status: 'running' },
    priority,
    effectivePriority: priority,
    position,
    explanation: `${priority} priority`,
    enteredAt: iso(T0 - 60_000),
    ...patch,
  };
}

/** A response generated at this clock's now plus the server's lead. */
function response(items: InboxItem[]): InboxResponse {
  return { items, generatedAt: iso(now() + SERVER_AHEAD_MS) };
}

beforeEach(() => {
  Effect.runSync(resetTestTime(T0));
});

describe('InboxNavigator', () => {
  it('inbox view model keeps the visible item while the order changes', () => {
    const navigator = new InboxNavigator(now);
    navigator.update(response([item('a', 1), item('b', 2), item('c', 3)]));
    expect(navigator.current()).toBeNull();
    expect(navigator.next()?.session.id).toBe('a');
    expect(navigator.position()).toEqual({ index: 1, total: 3 });

    // The order changes under the item on screen: c jumps to the top, a
    // drops to last. The item shown stays a.
    navigator.update(response([item('c', 1), item('b', 2), item('a', 3)]));
    expect(navigator.current()?.session.id).toBe('a');
    expect(navigator.position()).toEqual({ index: 3, total: 3 });

    // Next goes to the top of the new order, excluding the one on screen.
    expect(navigator.next()?.session.id).toBe('c');
    // ... and again: c is on screen, so b (the top without c) follows.
    expect(navigator.next()?.session.id).toBe('b');

    // Prev walks the visited items, not the order: c, then a.
    expect(navigator.prev()?.session.id).toBe('c');
    expect(navigator.prev()?.session.id).toBe('a');
    expect(navigator.canPrev()).toBe(false);
    expect(navigator.prev()).toBeNull();

    // An item that left the inbox (answered elsewhere) is still shown while
    // on screen, and no longer counts as waiting.
    navigator.update(response([item('c', 1), item('b', 2)]));
    expect(navigator.current()?.session.id).toBe('a');
    expect(navigator.currentWaits()).toBe(false);
    expect(navigator.position()).toBeNull();
    expect(navigator.peekNext()?.session.id).toBe('c');

    // Opening a session's page some other way makes it the item on screen.
    navigator.show('b');
    expect(navigator.current()?.session.id).toBe('b');
    expect(navigator.prev()?.session.id).toBe('a');
  });

  it('walks back only through inbox items, and forgets the screen when the operator leaves', () => {
    const navigator = new InboxNavigator(now);
    navigator.update(response([item('a', 1), item('b', 2)]));
    // A page that is not an inbox item (a working session), then Next.
    navigator.show('working');
    expect(navigator.next()?.session.id).toBe('a');
    // Prev has nowhere to go: the working session was never an item.
    expect(navigator.canPrev()).toBe(false);
    expect(navigator.prev()).toBeNull();
    expect(navigator.current()?.session.id).toBe('a');

    // On the dashboard nothing is on screen: Next considers the whole order
    // again, and Prev still comes back to the item that was shown.
    navigator.leave();
    expect(navigator.current()).toBeNull();
    expect(navigator.peekNext()?.session.id).toBe('a');
    expect(navigator.prev()?.session.id).toBe('a');
  });

  it('carries the place across a page load', () => {
    const before = new InboxNavigator(now);
    before.update(response([item('a', 1), item('b', 2)]));
    before.next();
    before.next();
    // A new page: a fresh navigator takes up the saved place, before and
    // after it has an order of its own.
    const after = new InboxNavigator(now);
    after.restore(JSON.parse(JSON.stringify(before.place())));
    expect(after.current()?.session.id).toBe('b');
    after.update(response([item('b', 1)]));
    expect(after.prev()?.session.id).toBe('a');
    expect(after.canPrev()).toBe(false);
  });

  it('Next does not skip visited items: it is the top of the order without the item on screen', () => {
    // specs/Inbox-Prioritization.md § Stability: "Next goes to the top of
    // the recomputed order, excluding the current item." Visiting an item
    // does not remove it from what Next considers.
    const navigator = new InboxNavigator(now);
    navigator.update(response([item('a', 1), item('b', 2), item('c', 3)]));
    expect(navigator.next()?.session.id).toBe('a');
    expect(navigator.next()?.session.id).toBe('b');
    // From b, Next goes back to a, already visited and still the top.
    expect(navigator.peekNext()?.session.id).toBe('a');
    expect(navigator.next()?.session.id).toBe('a');
    // A raised priority reorders what Next picks, visited or not.
    navigator.update(response([item('c', 1), item('b', 2), item('a', 3)]));
    expect(navigator.next()?.session.id).toBe('c');
    expect(navigator.next()?.session.id).toBe('b');
  });

  it('inbox navigator peek reports what Next and Prev would open', () => {
    // Inbox Prioritization M10 (specs/Inbox-Prioritization.md § Navigation,
    // Instant Next): the task-details page warms exactly the items peek()
    // names, so peek must be what Next and Prev then open, must leave the
    // item on screen out, must follow a change of order, and must not move.
    const navigator = new InboxNavigator(now);
    navigator.update(response([item('a', 1), item('b', 2), item('c', 3)]));
    navigator.show('a');
    const place = JSON.stringify(navigator.place());

    // Peeking, however often, moves nothing.
    for (let i = 0; i < 3; i++) {
      expect(navigator.peekNext()?.session.id).toBe('b');
      expect(navigator.peekPrev()).toBeNull();
    }
    expect(navigator.current()?.session.id).toBe('a');
    expect(JSON.stringify(navigator.place())).toBe(place);

    // What Next opens is what peekNext named, never the item on screen.
    const nextPeek = navigator.peekNext();
    expect(navigator.next()).toEqual(nextPeek);
    expect(navigator.current()?.session.id).toBe('b');
    expect(navigator.peekNext()?.session.id).toBe('a');

    // What Prev opens is what peekPrev named.
    expect(navigator.peekPrev()?.session.id).toBe('a');
    const prevPeek = navigator.peekPrev();
    expect(navigator.prev()).toEqual(prevPeek);

    // A new order changes the answer: c raised to the top is what Next would
    // open now, and the item on screen still stays out. The order is the
    // items' positions, not the order the response lists them in.
    navigator.update(response([item('b', 3), item('a', 2), item('c', 1)]));
    expect(navigator.current()?.session.id).toBe('a');
    expect(navigator.peekNext()?.session.id).toBe('c');

    // With a deeper history, peekPrev names the item visited last, each time.
    navigator.next(); // a -> c
    navigator.next(); // c -> a
    navigator.next(); // a -> c
    for (const expected of ['a', 'c', 'a']) {
      expect(navigator.peekPrev()?.session.id).toBe(expected);
      expect(navigator.prev()?.session.id).toBe(expected);
    }

    navigator.update(response([item('a', 1)]));
    expect(navigator.peekNext()).toBeNull();
  });

  it('stops at the end of the inbox', () => {
    const navigator = new InboxNavigator(now);
    navigator.update(response([item('only', 1)]));
    expect(navigator.next()?.session.id).toBe('only');
    expect(navigator.next()).toBeNull();
    expect(navigator.current()?.session.id).toBe('only');
  });
});

describe('countdown and chips', () => {
  it('inbox view model counts down and drops the countdown for learned confidence', () => {
    const navigator = new InboxNavigator(now);
    // Deadlines are server times: 3:12 left by the server's clock.
    const deadline = iso(T0 + SERVER_AHEAD_MS + 192_000);
    const exact = item('exact', 1, {
      cacheWarmth: { state: 'warm', confidence: 'exact', deadline },
      explanation: 'High priority · cache warm, 3:12 left',
    });
    const estimated = item('estimated', 2, {
      cacheWarmth: { state: 'warm', confidence: 'estimated', deadline },
    });
    const learned = item('learned', 3, {
      cacheWarmth: { state: 'warm', confidence: 'learned', deadline },
      explanation: 'Normal priority · cache likely warm',
    });
    navigator.update(response([exact, estimated, learned]));
    expect(navigator.serverNow()).toBe(T0 + SERVER_AHEAD_MS);

    const chip = (it: InboxItem) => warmthChip(it.cacheWarmth, navigator.serverNow());
    expect(chip(exact)).toEqual({ tone: 'warm', label: 'warm 3:12', countdown: '3:12' });
    expect(chip(estimated)?.label).toBe('warm 3:12');
    expect(chip(learned)).toEqual({ tone: 'warm', label: 'likely warm' });
    expect(liveExplanation(exact, navigator.serverNow())).toBe(
      'High priority · cache warm, 3:12 left',
    );

    // The clock moves 72 s: the countdowns decrease, the learned chip does not
    // gain one.
    Effect.runSync(advanceTime(72_000));
    expect(chip(exact)?.label).toBe('warm 2:00');
    expect(chip(estimated)?.label).toBe('warm 2:00');
    expect(chip(learned)?.label).toBe('likely warm');
    expect(liveExplanation(exact, navigator.serverNow())).toBe(
      'High priority · cache warm, 2:00 left',
    );
    expect(liveExplanation(learned, navigator.serverNow())).toBe(
      'Normal priority · cache likely warm',
    );

    // Past the deadline it is cold, whatever the server said at its read.
    Effect.runSync(advanceTime(121_000));
    expect(chip(exact)).toEqual({ tone: 'cold', label: 'cold' });
    expect(liveExplanation(exact, navigator.serverNow())).toBe('High priority · cache cold');
  });

  it('shows the compact card indicator and nothing for neutral or unknown surfaces', () => {
    const at = T0;
    const deadline = iso(at + 12 * 60_000 + 30_000);
    expect(warmthChip({ state: 'warm', confidence: 'exact', deadline }, at, true)?.label).toBe(
      'warm 12m',
    );
    expect(warmthChip({ state: 'expiring', confidence: 'exact', deadline }, at, true)?.label).toBe(
      'expiring',
    );
    expect(warmthChip({ state: 'cold', confidence: 'exact' }, at, true)?.label).toBe('cold');
    expect(warmthChip({ state: 'neutral', confidence: 'estimated' }, at)).toBeNull();
    expect(warmthChip({ state: 'unknown', confidence: 'estimated' }, at)).toBeNull();
    expect(warmthChip(undefined, at)).toBeNull();
    const long = iso(at + 70 * 60_000 + 5_000);
    expect(warmthChip({ state: 'warm', confidence: 'exact', deadline: long }, at)?.label).toBe(
      'warm 1:10:05',
    );
  });

  it('shows a priority chip for every level but normal', () => {
    expect(priorityChip('urgent')?.label).toBe('Urgent');
    expect(priorityChip('high')?.label).toBe('High');
    expect(priorityChip('low')?.label).toBe('Low');
    expect(priorityChip('normal')).toBeNull();
    expect(priorityChip(undefined)).toBeNull();
  });
});

describe('sortByInbox', () => {
  it('puts waiting sessions first in the server order, the rest as given', () => {
    const sessions = [{ id: 'x' }, { id: 'b' }, { id: 'y' }, { id: 'a' }];
    const sorted = sortByInbox(sessions, [item('a', 1), item('b', 2)]);
    expect(sorted.map(session => session.id)).toEqual(['a', 'b', 'x', 'y']);
  });
});

describe('inboxSessionLabel', () => {
  const session = (over: Partial<InboxSession>): InboxSession => ({
    id: '420a67fa-1c2d-4e5f-8a9b-0c1d2e3f4a5b',
    agent: 'claude',
    status: 'running',
    ...over,
  });

  it("uses the server's label when it sends one", () => {
    expect(
      inboxSessionLabel(
        session({ host: 'gpu-server-001', label: 'Claude Code on gpu-server-001 · 420a67fa' }),
      ),
    ).toBe('Claude Code on gpu-server-001 · 420a67fa');
  });

  it('falls back to the title, then the short id and host, never a bare full id', () => {
    expect(inboxSessionLabel(session({ title: 'Fix the parser', host: 'gpu-server-001' }))).toBe(
      'Fix the parser (gpu-server-001)',
    );
    expect(inboxSessionLabel(session({ host: 'gpu-server-001' }))).toBe(
      '420a67fa on gpu-server-001',
    );
    expect(inboxSessionLabel(session({}))).toBe('420a67fa');
  });
});

describe('inboxSessionTitle (SH-AREQ6)', () => {
  const session = (over: Partial<InboxSession>): InboxSession => ({
    id: '420a67fa-1c2d-4e5f-8a9b-0c1d2e3f4a5b',
    agent: 'claude',
    status: 'running',
    ...over,
  });
  const handle = (superseded?: boolean) => ({
    scope: 'host' as const,
    qualifier: 'nixos-ci-bare-003',
    name: 'session-handles@agent-upgrades',
    display: 'nixos-ci-bare-003:session-handles@agent-upgrades',
    ...(superseded ? { superseded } : {}),
  });

  it('sh_areq6_an_inbox_item_is_titled_by_the_full_handle', () => {
    expect(
      inboxSessionTitle(session({ handle: handle(), label: 'x · Fix it', title: 'Fix it' })),
    ).toBe('nixos-ci-bare-003:session-handles@agent-upgrades');
  });

  it('sh_areq6_without_a_held_handle_the_label_titles_it', () => {
    expect(inboxSessionTitle(session({ title: 'Fix the parser' }))).toBe('Fix the parser');
    expect(
      inboxSessionTitle(session({ handle: handle(true), title: 'Fix the parser', label: 'L' })),
    ).toBe('L');
  });
});

/**
 * An item no session raised (specs/Inbox-Prioritization.md § Inbox Items,
 * `unreviewed_note`; API.md § Inbox: `session` is absent and the explanation
 * names the item).
 */
describe('an item without a session', () => {
  const NOTE = '0f8c2a4e-1111-4c3b-9d0e-2a1b3c4d5e6f';
  function note(position: number, excerpt: string | null, id = NOTE): InboxItem {
    const name = excerpt === null ? "Note · couldn't transcribe" : `Note · ${excerpt}`;
    return {
      id: `note:${id}`,
      kind: 'unreviewed_note',
      priority: 'low',
      effectivePriority: 'low',
      position,
      explanation: `${name} · waiting 2 hours`,
      enteredAt: iso(T0 - 7_200_000),
      note: { id, capturedAt: iso(T0 - 7_200_000), surface: 'phone-app', excerpt },
    };
  }

  it('is keyed by its own id, and a session item by its session', () => {
    expect(inboxItemKey(note(1, 'rotate the key'))).toBe(`note:${NOTE}`);
    expect(inboxItemKey(item('a', 1))).toBe('a');
  });

  it('is titled by its note, or says the note could not be transcribed', () => {
    expect(inboxItemTitle(note(1, 'rotate the key'))).toBe('Note · rotate the key');
    expect(inboxItemTitle(note(1, null))).toBe("Note · couldn't transcribe");
    expect(
      inboxItemTitle(
        item('a', 1, { session: { id: 'a', agent: 'x', status: 'running', label: 'Fix it' } }),
      ),
    ).toBe('Fix it');
  });

  it('shows how long it has waited below its title, without naming it twice', () => {
    expect(inboxItemExplanation(note(1, 'rotate the key'), now())).toBe('waiting 2 hours');
    expect(inboxItemExplanation(note(1, null), now())).toBe('waiting 2 hours');
    expect(inboxItemExplanation(item('a', 1), now())).toBe('normal priority');
  });

  it('Next walks the notes in their order, beside the session items', () => {
    const navigator = new InboxNavigator(now);
    const second = '7a6b5c4d-2222-4e3f-8a9b-0c1d2e3f4a5b';
    navigator.update(
      response([item('a', 1), note(2, 'first note'), note(3, 'second note', second)]),
    );
    expect(navigator.next()?.session?.id).toBe('a');
    expect(navigator.next()?.id).toBe(`note:${NOTE}`);
    expect(navigator.position()).toEqual({ index: 2, total: 3 });
    expect(navigator.peekNext()?.session?.id).toBe('a');
    navigator.show(inboxItemKey(note(3, 'second note', second)));
    expect(navigator.current()?.note?.excerpt).toBe('second note');
    expect(navigator.prev()?.id).toBe(`note:${NOTE}`);
  });

  it('is not a session, so the session list never sorts by it', () => {
    const sessions = [{ id: 'x' }, { id: 'a' }];
    expect(sortByInbox(sessions, [note(1, 'n'), item('a', 2)]).map(s => s.id)).toEqual(['a', 'x']);
  });
});

describe('InboxNavigator with a search (WINBOX-REQ4)', () => {
  const tagged = (session: string, position: number, tags: string[]) =>
    item(session, position, { kind: 'async_feedback', tags });

  it('Next, Prev and the position walk only the matches, in the server order', () => {
    const navigator = new InboxNavigator(now);
    navigator.update(
      response([
        tagged('a', 1, ['bios']),
        tagged('b', 2, ['release-gate']),
        tagged('c', 3, ['bios', 'sitting-at:workstation']),
        tagged('d', 4, []),
      ]),
    );
    // Negative control: without a search, Next walks every item.
    expect(navigator.searchActive()).toBe(false);
    expect(navigator.peekNext()?.session?.id).toBe('a');
    expect(navigator.matching()).toHaveLength(4);

    navigator.setSearch('tag:bios');
    expect(navigator.searchActive()).toBe(true);
    expect(navigator.matching().map(i => i.session?.id)).toEqual(['a', 'c']);
    expect(navigator.next()?.session?.id).toBe('a');
    expect(navigator.position()).toEqual({ index: 1, total: 2 });
    // b is next in the order but does not match: Next skips to c.
    expect(navigator.next()?.session?.id).toBe('c');
    expect(navigator.position()).toEqual({ index: 2, total: 2 });
    expect(navigator.next()?.session?.id).toBe('a');

    // The order changes: c rises above a. The search keeps the server order.
    navigator.update(
      response([
        tagged('c', 1, ['bios', 'sitting-at:workstation']),
        tagged('b', 2, ['release-gate']),
        tagged('a', 3, ['bios']),
      ]),
    );
    expect(navigator.position()).toEqual({ index: 2, total: 2 });
    expect(navigator.peekNext()?.session?.id).toBe('c');
  });

  it('Back skips visited items that do not match, and keeps them for later', () => {
    const navigator = new InboxNavigator(now);
    navigator.update(
      response([tagged('a', 1, ['bios']), tagged('b', 2, ['x']), tagged('c', 3, ['bios'])]),
    );
    navigator.next(); // a
    navigator.next(); // b
    navigator.next(); // c
    navigator.setSearch('tag:bios');
    // Visited: a, b. Back skips b (no match) and goes to a.
    expect(navigator.peekPrev()?.session?.id).toBe('a');
    expect(navigator.prev()?.session?.id).toBe('a');
    expect(navigator.canPrev()).toBe(false);
    // Cleared: b is still in the history.
    navigator.setSearch('');
    expect(navigator.prev()?.session?.id).toBe('b');
  });

  it('a search with no matches leaves nowhere to go, and a session search matches by id', () => {
    const navigator = new InboxNavigator(now);
    navigator.update(response([tagged('a', 1, ['bios']), tagged('b', 2, [])]));
    navigator.setSearch('tag:nothing-has-this');
    expect(navigator.matching()).toEqual([]);
    expect(navigator.peekNext()).toBeNull();
    expect(navigator.next()).toBeNull();
    expect(navigator.position()).toBeNull();

    navigator.setSearch('session:b');
    expect(navigator.next()?.session?.id).toBe('b');
    expect(navigator.position()).toEqual({ index: 1, total: 1 });
    // Whitespace or an empty prefix is no search.
    navigator.setSearch('tag:  ');
    expect(navigator.searchActive()).toBe(false);
    expect(navigator.search()).toBe('');
  });
});
