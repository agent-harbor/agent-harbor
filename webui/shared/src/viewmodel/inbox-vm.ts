/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * The inbox's view model (specs/Inbox-Prioritization.md § "Navigation: Prev
 * and Next beside the Bell", § "Stability", § "Explanation").
 *
 * The server orders the inbox (`GET /api/v1/inbox`); nothing here computes an
 * order. This module keeps what a front end adds on top of the server's
 * order:
 *
 * - **Navigation** ({@link InboxNavigator}): the item on screen is never
 *   replaced while it is shown, whatever the order does; Next goes to the top
 *   of the current order excluding the item on screen; Prev walks back
 *   through the items visited, not through the order.
 * - **Countdown**: deadlines are server times, so the navigator keeps the
 *   offset between the server's clock and this one, read from the response's
 *   `generatedAt`, and counts down against the server's now. Time is read
 *   through an injected `now()` (the Clock service's in tests), never sampled
 *   behind the caller's back.
 * - **Chips**: the priority chip (none for `normal`) and the warmth chip
 *   ("warm 3:12", "likely warm" for a learned estimate, "expiring", "cold",
 *   nothing for neutral or unknown surfaces). Nothing here shows money: the
 *   server never sends a stake.
 *
 * Pure TypeScript with no framework imports, like the other view models.
 */

import type {
  InboxItem,
  InboxResponse,
  SessionCacheWarmth,
  SessionPriority,
} from '@agent-harbor/rest-client';

import { format, t } from '../l10n';
import { sessionHandleDisplay } from '../lib/session-handle.js';
import { inboxSearchMatcher } from './inbox-search.js';

/** The session an inbox item belongs to, when a session raised it. */
export type InboxSession = NonNullable<InboxItem['session']>;

/** An inbox item a session raised: every kind but the ones that need none. */
export type SessionInboxItem = InboxItem & { session: InboxSession };

/** Whether a session raised `item` (its `session` is present). */
export function hasSession(item: InboxItem): item is SessionInboxItem {
  return item.session !== undefined;
}

/**
 * What the navigator, the bell and the pages key an item by: its session,
 * whose page is the item's page, or the item's own id when no session raised
 * it (an `unreviewed_note`, a `call_verdict` of a call no session started;
 * specs/REST-Service/API.md § Inbox). A session id never takes the shape
 * `note:…` or `verdict:…`, so the two never meet.
 */
export function inboxItemKey(item: InboxItem): string {
  return item.session?.id ?? item.id;
}

/**
 * How an item no session raised is named, in the current locale: what it
 * stands for, as its explanation begins (specs/Inbox-Prioritization.md
 * § Inbox Items, "What it shows").
 */
function sessionlessTitle(item: InboxItem): string {
  if (item.kind === 'unreviewed_note') {
    const excerpt = item.note?.excerpt;
    return excerpt
      ? format(
          t({ comment: 'excerpt: the start of a voice note’s transcript.' })`Note · ${excerpt}`,
        )
      : format(t`Note · couldn't transcribe`);
  }
  if (item.kind === 'call_verdict' && item.call) {
    const title = item.call.title;
    return format(
      t({ comment: 'title: the title of the call the verdict is for.' })`Call verdict · ${title}`,
    );
  }
  return item.explanation;
}

/**
 * The name the server's own (English) explanation of an item no session
 * raised begins with, which {@link inboxItemExplanation} strips. It matches
 * server text, so it is never localized.
 */
function sessionlessExplanationPrefix(item: InboxItem): string {
  if (item.kind === 'unreviewed_note') {
    const excerpt = item.note?.excerpt;
    return excerpt ? `Note · ${excerpt}` : "Note · couldn't transcribe";
  }
  if (item.kind === 'call_verdict' && item.call) return `Call verdict · ${item.call.title}`;
  return item.explanation;
}

/** The title of any inbox item: its session's ({@link inboxSessionTitle}), else what it stands for. */
export function inboxItemTitle(item: InboxItem): string {
  return item.session ? inboxSessionTitle(item.session) : sessionlessTitle(item);
}

/** The tooltip of any inbox item's title ({@link inboxSessionTooltip}). */
export function inboxItemTooltip(item: InboxItem): string {
  return item.session ? inboxSessionTooltip(item.session) : sessionlessTitle(item);
}

/** A connected server missing from a daemon's merged inbox, and why. */
export type InboxDegradedServer = NonNullable<InboxResponse['degraded']>[number];

/**
 * How complete a server's persisted wait state is (`GET /api/v1/inbox`'s
 * `backfill` and `unknown`; specs/REST-Service/API.md § Inbox).
 */
export interface InboxIndexing {
  /** The backfill's progress while it runs; `null` once complete. */
  backfill: { done: number; total: number } | null;
  /** How many sessions' wait is not known yet. */
  unknown: number;
}

/** A clock reading in milliseconds since the epoch. */
export type NowFn = () => number;

/** `m:ss` below an hour, `h:mm:ss` from one; never negative. */
export function formatCountdown(leftMs: number): string {
  const secs = Math.max(0, Math.floor(leftMs / 1000));
  const hours = Math.floor(secs / 3600);
  const minutes = Math.floor(secs / 60) % 60;
  const seconds = secs % 60;
  const ss = String(seconds).padStart(2, '0');
  return hours > 0 ? `${hours}:${String(minutes).padStart(2, '0')}:${ss}` : `${minutes}:${ss}`;
}

/** `12m`, or `1h05m` from an hour, for the compact card indicator. */
export function formatMinutesLeft(leftMs: number): string {
  const minutes = Math.max(0, Math.floor(leftMs / 60_000));
  if (minutes < 60) {
    return format(
      t({
        comment: 'Compact time left: minutes is a number of minutes, m abbreviates minutes.',
      })`${minutes}m`,
    );
  }
  const hours = Math.floor(minutes / 60);
  const mm = String(minutes % 60).padStart(2, '0');
  return format(
    t({
      comment:
        'Compact time left: hours is a number of hours, mm two-digit minutes; h and m abbreviate hours and minutes.',
    })`${hours}h${mm}m`,
  );
}

export type PriorityTone = 'urgent' | 'high' | 'low';

export interface PriorityChip {
  level: SessionPriority;
  label: string;
  tone: PriorityTone;
}

/** The priority chip, or `null` for `normal` (and for a session without one). */
export function priorityChip(level: SessionPriority | undefined): PriorityChip | null {
  switch (level) {
    case 'urgent':
      return { level, label: format(t({ ctx: 'session priority' })`Urgent`), tone: 'urgent' };
    case 'high':
      return { level, label: format(t({ ctx: 'session priority' })`High`), tone: 'high' };
    case 'low':
      return { level, label: format(t({ ctx: 'session priority' })`Low`), tone: 'low' };
    default:
      return null;
  }
}

export type WarmthTone = 'warm' | 'expiring' | 'cold';

/** The chip text of a cold prompt cache. */
const coldLabel = () => format(t({ ctx: 'prompt cache' })`cold`);

export interface WarmthChip {
  tone: WarmthTone;
  /** The chip's text: "warm 3:12", "likely warm", "expiring 0:41", "cold". */
  label: string;
  /** The countdown alone, when the chip has one. */
  countdown?: string;
}

/**
 * The warmth chip at the server's `serverNowMs`, or `null` when there is
 * nothing to say (no estimate, a neutral or unknown surface).
 *
 * `compact` renders a card's indicator ("warm 12m"); otherwise the item
 * page's countdown ("warm 3:12"). An `exact` or `estimated` deadline counts
 * down; a `learned` one is a fitted lifetime, not a timer, and shows no
 * seconds.
 */
export function warmthChip(
  warmth: SessionCacheWarmth | undefined,
  serverNowMs: number,
  compact = false,
): WarmthChip | null {
  if (!warmth) return null;
  const deadlineMs = warmth.deadline ? Date.parse(warmth.deadline) : Number.NaN;
  const timed = Number.isFinite(deadlineMs) && warmth.confidence !== 'learned';
  const left = deadlineMs - serverNowMs;
  // The server's state was computed at its read; past the deadline the cache
  // is cold whatever it said.
  if ((warmth.state === 'warm' || warmth.state === 'expiring') && timed && left <= 0) {
    return { tone: 'cold', label: coldLabel() };
  }
  switch (warmth.state) {
    case 'warm': {
      if (!timed) return { tone: 'warm', label: format(t({ ctx: 'prompt cache' })`likely warm`) };
      const countdown = compact ? formatMinutesLeft(left) : formatCountdown(left);
      return {
        tone: 'warm',
        label: format(
          t({
            ctx: 'prompt cache',
            comment:
              'The prompt cache is warm; countdown: the time until it expires, e.g. 3:12 or 12m.',
          })`warm ${countdown}`,
        ),
        countdown,
      };
    }
    case 'expiring': {
      if (compact || !timed) {
        return { tone: 'expiring', label: format(t({ ctx: 'prompt cache' })`expiring`) };
      }
      const countdown = formatCountdown(left);
      return {
        tone: 'expiring',
        label: format(
          t({
            ctx: 'prompt cache',
            comment: 'The prompt cache is about to expire; countdown: the time left, e.g. 0:41.',
          })`expiring ${countdown}`,
        ),
        countdown,
      };
    }
    case 'cold':
      return { tone: 'cold', label: coldLabel() };
    default:
      return null;
  }
}

/**
 * The title of an inbox item: its session's full handle, `host:name`, when
 * the session holds one (SH-AREQ6; operator, 2026-11-30: the inbox item title
 * has room for it), else [`inboxSessionLabel`]. A superseded handle is not the
 * session's name any more and does not title it.
 */
export function inboxSessionTitle(session: InboxSession): string {
  const handle = sessionHandleDisplay(session);
  return handle && !handle.superseded ? handle.text : inboxSessionLabel(session);
}

/**
 * The tooltip of an inbox item's title: the server's label (which says what
 * the session is doing, its title or agent) when the handle titles the item,
 * else nothing beyond the title itself.
 */
export function inboxSessionTooltip(session: InboxSession): string {
  return inboxSessionLabel(session);
}

/**
 * How an inbox item names its session: the server's `label` (the title with
 * its host, else the agent, host and short id, computed once on the server
 * for every client). An older server sends none; then the title, else the
 * short id with the host, so a row never shows a bare full session id.
 */
export function inboxSessionLabel(session: InboxSession): string {
  if (session.label) return session.label;
  const host = session.host;
  const title = session.title;
  if (title) {
    return host
      ? format(
          t({
            comment: 'title: the session’s title; host: the machine it runs on.',
          })`${title} (${host})`,
        )
      : title;
  }
  const first = session.id.split('-')[0] ?? '';
  const short = first.length >= 6 ? first : session.id;
  return host
    ? format(
        t({
          comment: 'short: a short session id; host: the machine the session runs on.',
        })`${short} on ${host}`,
      )
    : short;
}

/**
 * The item's explanation with its countdown brought to `serverNowMs`: the
 * server wrote "cache warm, 4:40 left" when it ordered the inbox, and the
 * line must not stand still while it is shown.
 */
export function liveExplanation(item: InboxItem, serverNowMs: number): string {
  const deadline = item.cacheWarmth?.deadline;
  if (!deadline || item.cacheWarmth?.confidence === 'learned') return item.explanation;
  const left = Date.parse(deadline) - serverNowMs;
  if (!Number.isFinite(left)) return item.explanation;
  // The explanation is the server's English text, so the countdown spliced
  // into it stays English too.
  return item.explanation.replace(
    /cache warm, \d+(?::\d{2}){1,2} left/,
    left > 0 ? `cache warm, ${formatCountdown(left)} left` : 'cache cold',
  );
}

/**
 * The line under an item's title: {@link liveExplanation}, less the name an
 * item no session raised begins its explanation with, which its title
 * already shows ("Note · rotate the key · waiting 2 hours" reads "waiting 2
 * hours").
 */
export function inboxItemExplanation(item: InboxItem, serverNowMs: number): string {
  const line = liveExplanation(item, serverNowMs);
  if (item.session) return line;
  const name = `${sessionlessExplanationPrefix(item)} · `;
  return line.startsWith(name) ? line.slice(name.length) : line;
}

/** The operator's place in the inbox, as {@link InboxNavigator.place} saves it. */
export interface NavigatorPlace {
  current: string | null;
  visited: string[];
  /** The last copy of the items `current` and `visited` name. */
  items: InboxItem[];
}

/**
 * Prev / Next over the server's order (module docs).
 *
 * Items are keyed by {@link inboxItemKey}: an item's page is its session's
 * task-details page, so the session is what the operator is "on"; an item no
 * session raised has a page of its own (a note's is the Notes page focused on
 * it), keyed by the item's id.
 */
export class InboxNavigator {
  private order: InboxItem[] = [];
  /** The active search's query, as typed (specs/Inbox-Prioritization.md § Searching the inbox). */
  private query = '';
  /** The active search's matcher; `null` while nothing is searched. */
  private matcher: ((item: InboxItem) => boolean) | null = null;
  private offsetMs = 0;
  private currentSession: string | null = null;
  /** The last copy of each item seen, so an item that left still shows. */
  private known = new Map<string, InboxItem>();
  private visited: string[] = [];
  private missing: InboxDegradedServer[] = [];
  private indexing: InboxIndexing = { backfill: null, unknown: 0 };

  constructor(private readonly now: NowFn) {}

  /** Take a fresh order from the server. The item on screen stays. */
  update(response: InboxResponse): void {
    this.order = [...response.items].sort((a, b) => a.position - b.position);
    for (const item of this.order) this.known.set(inboxItemKey(item), item);
    this.missing = response.degraded ?? [];
    this.indexing = { backfill: response.backfill ?? null, unknown: response.unknown ?? 0 };
    const generated = Date.parse(response.generatedAt);
    if (Number.isFinite(generated)) this.offsetMs = generated - this.now();
  }

  /** The server's now, by this clock and the last response's offset. */
  serverNow(): number {
    return this.now() + this.offsetMs;
  }

  /**
   * The connected servers whose inbox the daemon could not read at the last
   * response: their items are missing from the order, not answered.
   */
  degraded(): readonly InboxDegradedServer[] {
    return this.missing;
  }

  /**
   * How complete the server's wait state was at the last response: the
   * backfill's progress and the sessions whose wait is not known yet, which
   * the order may be missing.
   */
  completeness(): InboxIndexing {
    return this.indexing;
  }

  /** The order as the server last sent it. */
  items(): readonly InboxItem[] {
    return this.order;
  }

  count(): number {
    return this.order.length;
  }

  /**
   * Search the inbox (WINBOX-REQ4): while the query has terms, Next, Prev and
   * the position walk only the items that match it, in the server's order. An
   * empty query clears the search. The item on screen and the visited history
   * are kept either way.
   */
  setSearch(query: string): void {
    this.query = query;
    this.matcher = inboxSearchMatcher(query);
  }

  /** The search as it was set (`''` while nothing is searched). */
  search(): string {
    return this.matcher ? this.query : '';
  }

  /** Whether a search narrows the walk. */
  searchActive(): boolean {
    return this.matcher !== null;
  }

  /** Whether `item` matches the active search (every item does while none is active). */
  matches(item: InboxItem): boolean {
    return this.matcher ? this.matcher(item) : true;
  }

  /** The items Next walks: the matches of the active search in the server's order, else all. */
  matching(): readonly InboxItem[] {
    const matcher = this.matcher;
    return matcher ? this.order.filter(item => matcher(item)) : this.order;
  }

  /** The item on screen: fresh when it is still in the order. */
  current(): InboxItem | null {
    if (this.currentSession === null) return null;
    return (
      this.order.find(item => inboxItemKey(item) === this.currentSession) ??
      this.known.get(this.currentSession) ??
      null
    );
  }

  /** Whether the item on screen still waits. */
  currentWaits(): boolean {
    return this.order.some(item => inboxItemKey(item) === this.currentSession);
  }

  /**
   * "2 of 5": the current item's place in the order, when it is in it; with a
   * search active, its place among the matches ("2 of 3 matching"), and `null`
   * when it does not match.
   */
  position(): { index: number; total: number } | null {
    const walk = this.matching();
    const index = walk.findIndex(item => inboxItemKey(item) === this.currentSession);
    return index < 0 ? null : { index: index + 1, total: walk.length };
  }

  /**
   * The item Next would open: the top of the order but the one on screen;
   * with a search active, the top of the matches (none while nothing matches).
   */
  peekNext(): InboxItem | null {
    return this.matching().find(item => inboxItemKey(item) !== this.currentSession) ?? null;
  }

  /** The copy of a visited item: fresh when it is still listed. */
  private copyOf(key: string): InboxItem | null {
    return this.order.find(item => inboxItemKey(item) === key) ?? this.known.get(key) ?? null;
  }

  /**
   * Where Prev goes in the visited history: the last visited item, or with a
   * search active the last one that matches; `-1` for nowhere.
   */
  private prevIndex(): number {
    for (let index = this.visited.length - 1; index >= 0; index -= 1) {
      const item = this.copyOf(this.visited[index]!);
      if (item ? this.matches(item) : !this.matcher) return index;
    }
    return -1;
  }

  /** The item Prev would open: the one visited last (the last that matches the search). */
  peekPrev(): InboxItem | null {
    const index = this.prevIndex();
    return index < 0 ? null : this.copyOf(this.visited[index]!);
  }

  canPrev(): boolean {
    return this.prevIndex() >= 0;
  }

  /** Move to the top of the order (excluding the item on screen). */
  next(): InboxItem | null {
    const target = this.peekNext();
    if (!target) return null;
    this.remember();
    this.currentSession = inboxItemKey(target);
    return target;
  }

  /**
   * Walk back to the previously visited item; with a search active, to the
   * last visited item that matches. The visited items it skips stay in the
   * history, so clearing the search walks back through them too.
   */
  prev(): InboxItem | null {
    const index = this.prevIndex();
    if (index < 0) return null;
    const [back] = this.visited.splice(index, 1);
    this.currentSession = back!;
    return this.current();
  }

  /**
   * The operator opened `sessionId`'s page some other way (a link, a card):
   * that is the item on screen now, and Prev comes back to the one before.
   * Opening the item already on screen changes nothing.
   */
  show(sessionId: string): void {
    if (sessionId === this.currentSession) return;
    this.remember();
    this.currentSession = sessionId;
  }

  /**
   * The operator left the item pages (the dashboard, another screen):
   * nothing is on screen, so Next considers the whole order; Prev still
   * comes back to the item that was.
   */
  leave(): void {
    this.remember();
    this.currentSession = null;
  }

  /**
   * Put the item on screen into the visited history, if it is an inbox
   * item: Prev walks inbox items only, so it always has a page to open.
   */
  private remember(): void {
    const current = this.currentSession;
    if (current === null || !this.known.has(current)) return;
    if (this.visited[this.visited.length - 1] !== current) this.visited.push(current);
  }

  /**
   * The operator's place (the item on screen, the visited history and the
   * items they name), to carry across a page load.
   */
  place(): NavigatorPlace {
    const ids = new Set([...this.visited, ...(this.currentSession ? [this.currentSession] : [])]);
    return {
      current: this.currentSession,
      visited: [...this.visited],
      items: [...ids].flatMap(id => {
        const item = this.known.get(id);
        return item ? [item] : [];
      }),
    };
  }

  /** Take up a place saved by {@link place}. */
  restore(place: NavigatorPlace): void {
    for (const item of place.items) {
      const key = inboxItemKey(item);
      if (!this.known.has(key)) this.known.set(key, item);
    }
    this.visited = place.visited.filter(id => this.known.has(id));
    this.currentSession = place.current;
  }

  /** The session on screen, as far as the inbox knows. */
  currentSessionId(): string | null {
    return this.currentSession;
  }
}

/**
 * The session list in inbox order (the dashboard's "Inbox order" sort):
 * waiting sessions first in the server's order, then the others in the order
 * given.
 */
export function sortByInbox<T extends { id: string }>(
  sessions: readonly T[],
  inbox: readonly InboxItem[],
): T[] {
  // Only a session's item places a session; one no session raised places none.
  const place = new Map(
    inbox.flatMap(item => (item.session ? [[item.session.id, item.position] as const] : [])),
  );
  return sessions
    .map((session, index) => ({ session, index, position: place.get(session.id) }))
    .sort((a, b) => {
      if (a.position !== undefined && b.position !== undefined) return a.position - b.position;
      if (a.position !== undefined) return -1;
      if (b.position !== undefined) return 1;
      return a.index - b.index;
    })
    .map(entry => entry.session);
}
