/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's API over REST (the routes proposed in ux-home-questions.md
 * P1 for Manager conversations and initiatives). A resource whose route the
 * server does not have yet (404, 405 or 501) is served from then on by the
 * fixture, reads and writes alike, and `mocked()` names it so the page can say
 * so. Any other failure is an error: the page shows it rather than made-up
 * data.
 */

import { createSignal } from 'solid-js';

import type { HomeApi } from './services';
import type {
  ConversationTurn,
  Initiative,
  ManagerConversation,
  ManagerConversationDetail,
  TreeSession,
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

export function createRestHomeApi(opts: RestHomeApiOptions): RestHomeApi {
  const base = opts.baseUrl ?? '/api/v1';
  const [mocked, setMocked] = createSignal<HomeResource[]>([]);
  const isMocked = (r: HomeResource) => mocked().includes(r);

  async function call<T>(path: string, init?: RequestInit): Promise<T> {
    const res = await opts.fetch(`${base}${path}`, {
      ...init,
      headers: { accept: 'application/json', 'content-type': 'application/json', ...init?.headers },
    });
    if (MISSING_ROUTE.has(res.status)) throw new MissingRoute(path);
    if (!res.ok) throw new Error(`${init?.method ?? 'GET'} ${base}${path}: ${res.status}`);
    return (await res.json()) as T;
  }

  /** Runs `live` unless the resource fell back already; falls back on a missing route. */
  async function via<T>(r: HomeResource, live: () => Promise<T>, fixture: () => Promise<T>) {
    if (isMocked(r)) return fixture();
    try {
      return await live();
    } catch (error) {
      if (!(error instanceof MissingRoute)) throw error;
      setMocked(prev => (prev.includes(r) ? prev : [...prev, r]));
      return fixture();
    }
  }

  const post = (body?: unknown): RequestInit => ({
    method: 'POST',
    body: JSON.stringify(body ?? {}),
  });
  const conv = (id: string) => `/manager/conversations/${encodeURIComponent(id)}`;
  const f = opts.fallback;

  return {
    mocked,
    listConversations: () =>
      via(
        'conversations',
        async () => (await call<{ items: ManagerConversation[] }>('/manager/conversations')).items,
        () => f.listConversations(),
      ),
    getConversation: id =>
      via(
        'conversations',
        () => call<ManagerConversationDetail>(conv(id)),
        () => f.getConversation(id),
      ),
    startConversation: req =>
      via(
        'conversations',
        () => call<ManagerConversation>('/manager/conversations', post(req)),
        () => f.startConversation(req),
      ),
    sendMessage: (id, message) =>
      via(
        'conversations',
        async () =>
          (await call<{ turn: ConversationTurn }>(`${conv(id)}/messages`, post({ message }))).turn,
        () => f.sendMessage(id, message),
      ),
    settleConversation: id =>
      via(
        'conversations',
        () => call<ManagerConversation>(`${conv(id)}/settle`, post()),
        () => f.settleConversation(id),
      ),
    reopenConversation: id =>
      via(
        'conversations',
        () => call<ManagerConversation>(`${conv(id)}/reopen`, post()),
        () => f.reopenConversation(id),
      ),
    listInitiatives: () =>
      via(
        'initiatives',
        async () => (await call<{ items: Initiative[] }>('/initiatives?state=active')).items,
        () => f.listInitiatives(),
      ),
    listSessions: () =>
      opts.listSessions
        ? opts.listSessions()
        : via(
            'sessions',
            () => Promise.reject(new MissingRoute('sessions')),
            () => f.listSessions(),
          ),
  };
}
