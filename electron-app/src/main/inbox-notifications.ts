/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * OS notifications for inbox items that wait for the operator's input
 * (DAPP-AREQ3 item 4, `specs/Agent-Harbor-GUI.md`; the "needs input"
 * notification of `specs/Self-Hosted-Fleet.md` §3.8).
 *
 * The app follows the daemon's `GET /api/v1/inbox` (the inbox the WebUI
 * shows, `specs/REST-Service/API.md` § Inbox), which on a daemon connected to
 * a hub also carries the hub's items. An item of a kind that needs the
 * operator (a question, a permission gate, a login request, an ended turn)
 * raises one notification when it first appears; clicking it opens the
 * item's session.
 * The items already waiting when the app starts are the baseline and raise
 * none: the WebUI's inbox shows them, and a burst of notifications for old
 * items at every launch would be noise. Asynchronous feedback does not
 * notify.
 *
 * Parsing and the diff are pure functions, tested without Electron; the
 * poller takes its fetch and timers by injection, as `tray-feedback-feed.ts`.
 */

type FetchImpl = typeof fetch;
type SetTimeoutImpl = typeof setTimeout;
type ClearTimeoutImpl = typeof clearTimeout;

/**
 * The inbox item kinds that wait for the operator's input: a question, a
 * permission gate, a login request, an approval request (an irreversible
 * outward step only a person holding the grant may approve), and a session whose turn ended and that
 * waits for its next prompt (the inbox's own reading of "waiting for you",
 * a sudo or egress gate that stopped one of its commands (a security
 * approval),
 * `specs/Inbox-Prioritization.md`). Asynchronous feedback does not block a
 * session and does not notify.
 */
export const AWAITING_INPUT_KINDS: ReadonlySet<string> = new Set([
  'blocked_question',
  'permission_gate',
  'login_request',
  'approval_request',
  'ended_turn',
  'security_approval',
]);

/** What a notification needs from one inbox item. */
export interface InboxNotificationItem {
  /**
   * The item's identity: its id (stable while it waits) qualified by its
   * server, since ids are only unique per server.
   */
  key: string;
  id: string;
  kind: string;
  sessionId: string;
  title: string;
  /** The connected server the item comes from, when not this machine. */
  server: string | null;
}

/** Bound untrusted text: one line, at most `max` characters. */
function line(text: unknown, max: number): string {
  if (typeof text !== 'string') return '';
  const flat = text.replace(/\s+/g, ' ').trim();
  return flat.length > max ? `${flat.slice(0, max - 1)}…` : flat;
}

/**
 * The items of an inbox response that wait for input. Anything malformed is
 * skipped: the response comes over HTTP and is not trusted to have a shape.
 */
export function parseAwaitingInputItems(body: unknown): InboxNotificationItem[] {
  const items = (body as { items?: unknown } | null)?.items;
  if (!Array.isArray(items)) return [];
  const result: InboxNotificationItem[] = [];
  for (const raw of items) {
    const item = raw as {
      id?: unknown;
      kind?: unknown;
      server?: unknown;
      session?: { id?: unknown; title?: unknown; server?: unknown };
    } | null;
    if (!item || typeof item.id !== 'string' || typeof item.kind !== 'string') continue;
    if (!AWAITING_INPUT_KINDS.has(item.kind)) continue;
    const sessionId = item.session?.id;
    if (typeof sessionId !== 'string' || sessionId.length === 0) continue;
    const server = line(item.server ?? item.session?.server, 80);
    result.push({
      key: `${server}|${item.id}`,
      id: item.id,
      kind: item.kind,
      sessionId,
      title: line(item.session?.title, 120),
      server: server.length > 0 ? server : null,
    });
  }
  return result;
}

/** The items of `next` whose keys `seen` does not hold. */
export function newItems(
  seen: ReadonlySet<string>,
  next: readonly InboxNotificationItem[],
): InboxNotificationItem[] {
  return next.filter(item => !seen.has(item.key));
}

/** The notification for `item`. */
export function inboxNotification(item: InboxNotificationItem): { title: string; body: string } {
  const title =
    item.kind === 'login_request'
      ? 'A session needs you to sign in'
      : item.kind === 'approval_request'
        ? 'A session needs your approval'
        : item.kind === 'permission_gate'
          ? 'A session asks for permission'
          : item.kind === 'ended_turn'
            ? 'A session is waiting for your next prompt'
            : 'A session is waiting for your answer';
  const where = item.server ? ` (on ${item.server})` : '';
  const body = `${item.title || 'Untitled session'}${where}`;
  return { title, body };
}

/** The WebUI route that opens `item`'s session (as the WebUI's inbox links it). */
export function inboxItemRoute(item: InboxNotificationItem): string {
  return `/tasks/${encodeURIComponent(item.sessionId)}`;
}

export interface InboxNotifierOptions {
  fetchImpl?: FetchImpl;
  setTimeoutImpl?: SetTimeoutImpl;
  clearTimeoutImpl?: ClearTimeoutImpl;
  pollIntervalMs?: number;
  logger?: Pick<Console, 'warn'>;
}

const DEFAULT_POLL_INTERVAL_MS = 15_000;

/**
 * How many item ids are remembered. Ids are kept after their items leave the
 * inbox, so an item that drops out while a hub is unreachable does not notify
 * again when it returns; the oldest are forgotten past this many.
 */
export const SEEN_LIMIT = 5_000;

/** Polls the daemon's inbox and reports each new item awaiting input once. */
export class InboxNotifier {
  private readonly notify: (item: InboxNotificationItem) => void;
  private readonly fetchImpl: FetchImpl;
  private readonly setTimeoutImpl: SetTimeoutImpl;
  private readonly clearTimeoutImpl: ClearTimeoutImpl;
  private readonly pollIntervalMs: number;
  private readonly logger: Pick<Console, 'warn'>;

  private baseUrl: string | null = null;
  private timer: ReturnType<typeof setTimeout> | null = null;
  private generation = 0;
  /** Keys already notified or present at the baseline; null until the baseline. */
  private seen: Set<string> | null = null;

  constructor(notify: (item: InboxNotificationItem) => void, options: InboxNotifierOptions = {}) {
    this.notify = notify;
    this.fetchImpl = options.fetchImpl ?? fetch;
    this.setTimeoutImpl = options.setTimeoutImpl ?? setTimeout;
    this.clearTimeoutImpl = options.clearTimeoutImpl ?? clearTimeout;
    this.pollIntervalMs = options.pollIntervalMs ?? DEFAULT_POLL_INTERVAL_MS;
    this.logger = options.logger ?? console;
  }

  /**
   * Follow `baseUrl`'s inbox. A restart against the same URL keeps what was
   * seen, so a daemon restart does not re-notify; another URL starts over.
   */
  start(baseUrl: string): void {
    if (this.baseUrl === baseUrl && this.timer !== null) return;
    if (this.baseUrl !== null && this.baseUrl !== baseUrl) this.seen = null;
    this.halt();
    this.baseUrl = baseUrl;
    void this.poll(this.generation);
  }

  /** Stop polling; what was seen is kept for a restart against the same URL. */
  stop(): void {
    this.halt();
  }

  private halt(): void {
    this.generation += 1;
    if (this.timer !== null) {
      this.clearTimeoutImpl(this.timer);
      this.timer = null;
    }
  }

  /** Fetch the inbox once and notify about new items awaiting input. */
  async poll(generation = this.generation): Promise<void> {
    const baseUrl = this.baseUrl;
    if (baseUrl === null || generation !== this.generation) return;
    try {
      const response = await this.fetchImpl(`${baseUrl.replace(/\/+$/, '')}/api/v1/inbox`, {
        headers: { accept: 'application/json' },
      });
      if (!response.ok) throw new Error(`inbox answered ${response.status}`);
      const items = parseAwaitingInputItems(await response.json());
      if (generation !== this.generation) return;
      if (this.seen === null) {
        this.seen = new Set(items.map(item => item.key));
      } else {
        for (const item of newItems(this.seen, items)) {
          this.seen.add(item.key);
          this.notify(item);
        }
        // A Set iterates in insertion order: drop the oldest ids first.
        for (const id of this.seen) {
          if (this.seen.size <= SEEN_LIMIT) break;
          this.seen.delete(id);
        }
      }
    } catch (error) {
      this.logger.warn('[inbox-notifications] inbox poll failed:', error);
    } finally {
      if (generation === this.generation && this.baseUrl !== null) {
        if (this.timer !== null) this.clearTimeoutImpl(this.timer);
        this.timer = this.setTimeoutImpl(() => {
          this.timer = null;
          void this.poll(generation);
        }, this.pollIntervalMs);
      }
    }
  }
}
