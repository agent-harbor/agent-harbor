/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's API over REST: ux-ledger's proposal v1 for Manager
 * conversations, and the provisional initiatives route. Whether a resource is
 * served by the fixture is decided once per tab by its list route: a 404, 405
 * or 501 there means the server does not have the resource yet, and from then
 * on its reads and writes go to the fixture and `mocked()` names it, so the
 * page can say so. A 404 on one record is that record missing
 * (`HomeNotFoundError`); any other failure is an error (`HomeProblemError`,
 * with the server's problem detail), never a reason to show made-up data.
 */

import { createSignal } from 'solid-js';

import type { HomeApi } from './services';
import { HomeNotFoundError, HomeProblemError } from './types';
import type {
  Conversation,
  ConversationList,
  ConversationSummary,
  Initiative,
  TreeSession,
  Turn,
} from './types';

export type HomeResource = 'conversations' | 'initiatives' | 'sessions';

export interface RestHomeApiOptions {
  fetch: (input: string, init?: RequestInit) => Promise<Response>;
  fallback: HomeApi;
  /** The REST base; `/api/v1` by default. */
  baseUrl?: string;
  /** The session list, when the caller reads it its own way (the app's API client). */
  listSessions?: () => Promise<TreeSession[]>;
}

const MISSING_ROUTE = new Set([404, 405, 501]);

class MissingRoute extends Error {}

export interface RestHomeApi extends HomeApi {
  mocked: () => HomeResource[];
}

async function problemOf(res: Response): Promise<Record<string, unknown> | undefined> {
  try {
    const body: unknown = await res.json();
    return body && typeof body === 'object' ? (body as Record<string, unknown>) : undefined;
  } catch {
    return undefined;
  }
}

export function createRestHomeApi(opts: RestHomeApiOptions): RestHomeApi {
  const base = opts.baseUrl ?? '/api/v1';
  const f = opts.fallback;
  const [mocked, setMocked] = createSignal<HomeResource[]>([]);
  const isMocked = (r: HomeResource) => mocked().includes(r);
  const markMocked = (r: HomeResource) =>
    setMocked(prev => (prev.includes(r) ? prev : [...prev, r]));

  async function call<T>(path: string, init?: RequestInit, listRoute = false): Promise<T> {
    const res = await opts.fetch(`${base}${path}`, {
      ...init,
      headers: { accept: 'application/json', 'content-type': 'application/json', ...init?.headers },
    });
    if (listRoute && MISSING_ROUTE.has(res.status)) throw new MissingRoute(path);
    if (res.status === 404) throw new HomeNotFoundError(`${base}${path}: 404 not found`);
    if (!res.ok) {
      const problem = await problemOf(res);
      const detail = (problem?.['detail'] ?? problem?.['title']) as string | undefined;
      throw new HomeProblemError(
        `${init?.method ?? 'GET'} ${base}${path}: ${res.status}${detail ? ` ${detail}` : ''}`,
        res.status,
        problem,
      );
    }
    if (res.status === 204) return undefined as T;
    return (await res.json()) as T;
  }

  /** The list read that decides, the first time, whether the resource is the fixture's. */
  const decided = new Map<HomeResource, Promise<unknown>>();
  function listVia<T>(r: HomeResource, live: () => Promise<T>, fixture: () => Promise<T>) {
    const read = async () => {
      if (isMocked(r)) return fixture();
      try {
        return await live();
      } catch (error) {
        if (!(error instanceof MissingRoute)) throw error;
        markMocked(r);
        return fixture();
      }
    };
    const result = read();
    if (!decided.has(r))
      decided.set(
        r,
        result.catch(() => undefined),
      );
    return result;
  }

  const listConversations = () =>
    listVia<ConversationSummary[]>(
      'conversations',
      async () => (await call<ConversationList>('/manager/conversations', undefined, true)).items,
      () => f.listConversations(),
    );

  /** A record read or write, once the list route decided: the server or the fixture. */
  async function conversations<T>(live: () => Promise<T>, fixture: () => Promise<T>) {
    if (!decided.has('conversations')) await listConversations().catch(() => undefined);
    else await decided.get('conversations');
    return isMocked('conversations') ? fixture() : live();
  }

  const post = (body?: unknown): RequestInit => ({
    method: 'POST',
    body: JSON.stringify(body ?? {}),
  });
  const conv = (id: string) => `/manager/conversations/${encodeURIComponent(id)}`;

  return {
    mocked,
    listConversations,
    getConversation: id =>
      conversations(
        () => call<Conversation>(conv(id)),
        () => f.getConversation(id),
      ),
    startConversation: req =>
      conversations(
        () => call<Conversation>('/manager/conversations', post(req)),
        () => f.startConversation(req),
      ),
    postTurn: (id, text) =>
      conversations(
        () => call<Turn>(`${conv(id)}/turns`, post({ text })),
        () => f.postTurn(id, text),
      ),
    markRead: (id, seq) =>
      conversations(
        () => call<undefined>(`${conv(id)}/read`, post(seq === undefined ? {} : { seq })),
        () => f.markRead(id, seq),
      ),
    settleConversation: (id, note) =>
      conversations(
        () => call<ConversationSummary>(`${conv(id)}/settle`, post(note ? { note } : {})),
        () => f.settleConversation(id, note),
      ),
    reopenConversation: id =>
      conversations(
        () => call<ConversationSummary>(`${conv(id)}/reopen`, post()),
        () => f.reopenConversation(id),
      ),
    listInitiatives: () =>
      listVia<Initiative[]>(
        'initiatives',
        async () =>
          (await call<{ items: Initiative[] }>('/initiatives?state=active', undefined, true)).items,
        () => f.listInitiatives(),
      ),
    listSessions: () => {
      if (opts.listSessions) return opts.listSessions();
      markMocked('sessions');
      return f.listSessions();
    },
  };
}
