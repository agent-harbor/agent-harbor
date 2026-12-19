/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Attach to an existing provider conversation and observe it live
 * (`specs/Cloud-Session-Event-Capture.md` § Electron/CDP Attach & Live
 * Observation Protocol, CACP-AREQ2, CACP-AREQ3).
 *
 * The automation host's `attachSession`, `observeSessionEvents` and
 * `detachSession` (`automation-rpc.ts`) are built on this module. It holds
 * the parts that need no browser, so they are unit-tested without Electron:
 *
 * - request validation and the conversation id a URL or id names;
 * - the stable ids every history item and live event carries, which the CLI
 *   deduplicates by (a re-sent item is delivered once);
 * - the history after a cursor;
 * - {@link LiveTurnDiffer}: successive snapshots of a page's conversation
 *   turns into the stream events (`ChatStreamEventJson` shapes plus
 *   `user_message`) of what changed — the DOM-observer fallback the spec
 *   names, used where a site adapter has no structured network frames;
 * - {@link AttachedSessionTable}: at most one observer per
 *   `(profile, conversation URL)`, so a second attach reuses the page
 *   instead of opening another (CACP-AREQ5).
 *
 * A detach stops the local observer (and may close its hidden page); it
 * never closes, deletes or cancels the remote conversation.
 */

import { createHash } from 'crypto';

/** One normalized conversation turn (as the adapters' extractors give it). */
export interface ObservedTurn {
  role: 'user' | 'assistant' | 'system';
  content: string;
}

/** An `attachSession` request, validated. */
export interface AttachSessionRequest {
  service: string;
  targetUrlOrId: string;
  profilePath: string;
  /** Only history items after this id are answered. */
  cursor?: string;
  /** Seconds. */
  timeout?: number;
}

/** A `detachSession` request, validated. */
export interface DetachSessionRequest {
  automationSessionId: string;
  closePage: boolean;
}

/** One history item of `attachSession`'s `initialHistory`. */
export interface HistoryItem {
  id: string;
  turnIndex: number;
  role: ObservedTurn['role'];
  content: string;
}

/** One live event of an `observeSessionEvents` notification. */
export interface LiveEvent {
  id: string;
  turnIndex: number;
  event: 'user_message' | 'text_delta' | 'completed' | 'failed';
  content?: string;
  error?: string;
  code?: string;
}

/** A conversation id: what providers use, safe in a URL path segment. */
const CONVERSATION_ID = /^[A-Za-z0-9._:-]{1,200}$/;

export class AttachRequestError extends Error {}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/** Validate `attachSession` params; `isProvider` names the known services. */
export function validateAttachSessionRequest(
  params: unknown,
  isProvider: (service: string) => boolean,
): AttachSessionRequest {
  if (!isObject(params)) throw new AttachRequestError('attachSession requires an object');
  const { service, targetUrlOrId, profilePath, cursor, timeout } = params;
  if (typeof service !== 'string' || !isProvider(service)) {
    throw new AttachRequestError(`unknown service ${JSON.stringify(service)}`);
  }
  if (typeof targetUrlOrId !== 'string' || targetUrlOrId.trim() === '') {
    throw new AttachRequestError('targetUrlOrId must be a non-empty string');
  }
  if (typeof profilePath !== 'string' || profilePath.trim() === '') {
    throw new AttachRequestError('profilePath must be a non-empty string');
  }
  if (cursor !== undefined && typeof cursor !== 'string') {
    throw new AttachRequestError('cursor must be a string');
  }
  if (timeout !== undefined && (typeof timeout !== 'number' || !(timeout > 0))) {
    throw new AttachRequestError('timeout must be a positive number');
  }
  // Validates the target now, so a malformed one never opens a page.
  conversationIdOf(targetUrlOrId);
  return {
    service,
    targetUrlOrId: targetUrlOrId.trim(),
    profilePath,
    cursor: cursor as string | undefined,
    timeout: timeout as number | undefined,
  };
}

/** Validate `detachSession` params. `closePage` defaults to true. */
export function validateDetachSessionRequest(params: unknown): DetachSessionRequest {
  if (!isObject(params)) throw new AttachRequestError('detachSession requires an object');
  const { automationSessionId, closePage } = params;
  if (typeof automationSessionId !== 'string' || automationSessionId === '') {
    throw new AttachRequestError('automationSessionId must be a non-empty string');
  }
  if (closePage !== undefined && typeof closePage !== 'boolean') {
    throw new AttachRequestError('closePage must be a boolean');
  }
  return { automationSessionId, closePage: closePage !== false };
}

/**
 * The conversation id a target names: the last path segment of an `https`
 * URL, or the target itself. Throws for anything else.
 */
export function conversationIdOf(targetUrlOrId: string): string {
  const target = targetUrlOrId.trim();
  let id = target;
  if (target.includes('://')) {
    let url: URL;
    try {
      url = new URL(target);
    } catch {
      throw new AttachRequestError(`${JSON.stringify(target)} is not a URL`);
    }
    if (url.protocol !== 'https:') {
      throw new AttachRequestError(`${JSON.stringify(target)} is not an https URL`);
    }
    const segments = url.pathname.split('/').filter(segment => segment !== '');
    id = segments[segments.length - 1] ?? '';
  }
  if (!CONVERSATION_ID.test(id) || id === '.' || id === '..') {
    throw new AttachRequestError(`${JSON.stringify(targetUrlOrId)} names no conversation id`);
  }
  return id;
}

function digest(text: string): string {
  return createHash('sha256').update(text).digest('hex').slice(0, 12);
}

/** The id of a whole turn: stable for the same turn content and position. */
export function turnItemId(turnIndex: number, turn: ObservedTurn): string {
  return `turn:${turnIndex}:${turn.role}:${digest(turn.content)}`;
}

/** The history items of `turns`, after the item `cursor` when it is one of them. */
export function historyItems(turns: ObservedTurn[], cursor?: string): HistoryItem[] {
  const items = turns
    .map((turn, turnIndex) => ({
      id: turnItemId(turnIndex, turn),
      turnIndex,
      role: turn.role,
      content: turn.content,
    }))
    .filter(item => item.content.trim() !== '');
  if (cursor === undefined) return items;
  const at = items.findIndex(item => item.id === cursor);
  return at < 0 ? items : items.slice(at + 1);
}

/**
 * Successive snapshots of a conversation's turns into live events.
 *
 * - A new user turn is a `user_message` (typed on the provider's own page,
 *   or by another client).
 * - A new or growing assistant turn is a `text_delta` of what was added;
 *   its id names the turn and the offset, so the same growth is the same
 *   event.
 * - An assistant turn followed by a new turn is `completed`.
 *
 * A snapshot that shrinks (the page re-rendered, an edited message) re-bases
 * the differ on it without events: nothing is invented for text that went
 * away.
 */
export class LiveTurnDiffer {
  private seen: ObservedTurn[];
  private completed = new Set<number>();

  constructor(initial: ObservedTurn[]) {
    this.seen = initial.map(turn => ({ ...turn }));
    // Every assistant turn of the history that a later turn follows is
    // complete already.
    for (let i = 0; i + 1 < initial.length; i += 1) {
      if (initial[i].role === 'assistant') this.completed.add(i);
    }
  }

  next(turns: ObservedTurn[]): LiveEvent[] {
    const events: LiveEvent[] = [];
    if (turns.length < this.seen.length) {
      this.seen = turns.map(turn => ({ ...turn }));
      return events;
    }
    for (let i = 0; i < turns.length; i += 1) {
      const turn = turns[i];
      const before = this.seen[i];
      if (before !== undefined && before.role !== turn.role) {
        // A different turn at a known position: re-base.
        this.seen = turns.map(t => ({ ...t }));
        return events;
      }
      // A turn after an assistant turn completes that turn: reported
      // before what the new turn says.
      if (i > 0 && turns[i - 1].role === 'assistant' && !this.completed.has(i - 1)) {
        this.completed.add(i - 1);
        events.push({ id: `turn:${i - 1}:completed`, turnIndex: i - 1, event: 'completed' });
      }
      const known = before?.content ?? '';
      if (turn.role === 'user') {
        if (before === undefined && turn.content.trim() !== '') {
          events.push({
            id: turnItemId(i, turn),
            turnIndex: i,
            event: 'user_message',
            content: turn.content,
          });
        }
      } else if (turn.role === 'assistant') {
        if (turn.content.length > known.length && turn.content.startsWith(known)) {
          events.push({
            id: `turn:${i}:delta:${known.length}:${digest(turn.content.slice(known.length))}`,
            turnIndex: i,
            event: 'text_delta',
            content: turn.content.slice(known.length),
          });
        }
      }
    }
    this.seen = turns.map(turn => ({ ...turn }));
    return events;
  }
}

/** One attached conversation, as the table keeps it. */
export interface AttachedSession<Handle> {
  automationSessionId: string;
  profilePath: string;
  resolvedUrl: string;
  handle: Handle;
}

/**
 * The host's attached conversations: at most one per `(profile, resolved
 * URL)`. A second attach of the same conversation gets the first one's
 * session and page.
 */
export class AttachedSessionTable<Handle> {
  private byId = new Map<string, AttachedSession<Handle>>();

  private static key(profilePath: string, resolvedUrl: string): string {
    return `${profilePath}\u0000${resolvedUrl}`;
  }

  find(profilePath: string, resolvedUrl: string): AttachedSession<Handle> | undefined {
    const key = AttachedSessionTable.key(profilePath, resolvedUrl);
    for (const session of this.byId.values()) {
      if (AttachedSessionTable.key(session.profilePath, session.resolvedUrl) === key) {
        return session;
      }
    }
    return undefined;
  }

  add(session: AttachedSession<Handle>): void {
    if (this.find(session.profilePath, session.resolvedUrl)) {
      throw new AttachRequestError(`${session.resolvedUrl} is attached already`);
    }
    this.byId.set(session.automationSessionId, session);
  }

  get(automationSessionId: string): AttachedSession<Handle> | undefined {
    return this.byId.get(automationSessionId);
  }

  remove(automationSessionId: string): AttachedSession<Handle> | undefined {
    const session = this.byId.get(automationSessionId);
    this.byId.delete(automationSessionId);
    return session;
  }

  get size(): number {
    return this.byId.size;
  }

  all(): AttachedSession<Handle>[] {
    return [...this.byId.values()];
  }
}
