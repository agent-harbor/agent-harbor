/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's API over REST: ux-ledger's proposal v1 for Manager
 * conversations, and the provisional initiatives route. It shows only what
 * the server answers, never fixture data: a 404, 405 or 501 on a list route
 * means the server does not serve the resource, which is an error
 * (`HomeProblemError` naming the route) that the page shows in its designed
 * error state (HOME-25: the error and Retry, nothing made up). A 404 on one
 * record is that record missing (`HomeNotFoundError`); any other failure is
 * an error with the server's problem detail.
 */

import { assertDeliveryAccepted, type FeedbackResponseItem } from '@agent-harbor/rest-client';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import type { HomeApi } from './services';
import { HomeNotFoundError, HomeProblemError, HomeQuestionsUnavailable } from './types';
import type {
  Conversation,
  ConversationList,
  ConversationSummary,
  InitiativeList,
  TreeSession,
  Turn,
} from './types';

export interface RestHomeApiOptions {
  fetch: (input: string, init?: RequestInit) => Promise<Response>;
  /** The REST base; `/api/v1` by default. */
  baseUrl?: string;
  /** The session list, read the caller's own way (the app's API client). */
  listSessions: () => Promise<TreeSession[]>;
}

/** The statuses by which a server says it does not serve a route at all. */
const MISSING_ROUTE = new Set([404, 405, 501]);

export type RestHomeApi = HomeApi;

async function problemOf(res: Response): Promise<Record<string, unknown> | undefined> {
  try {
    const body: unknown = await res.json();
    return body && typeof body === 'object' ? (body as Record<string, unknown>) : undefined;
  } catch {
    return undefined;
  }
}

/** A list route this server does not serve: "GET /api/v1/initiatives: 404 (…)". */
function notServed(request: string, code: number): string {
  // The status code stays plain digits, as HTTP names it.
  const status = String(code);
  return format(
    t({
      comment: 'request: an HTTP method and path; status: an HTTP status code',
    })`${request}: ${status} (this server does not serve it)`,
  );
}

/** A record the server does not have: "/api/v1/manager/conversations/c1: 404 not found". */
function notFound(route: string): string {
  return format(t({ comment: 'route: an API path' })`${route}: 404 not found`);
}

export function createRestHomeApi(opts: RestHomeApiOptions): RestHomeApi {
  const base = opts.baseUrl ?? '/api/v1';

  async function call<T>(path: string, init?: RequestInit, listRoute = false): Promise<T> {
    const method = init?.method ?? 'GET';
    const res = await opts.fetch(`${base}${path}`, {
      ...init,
      headers: { accept: 'application/json', 'content-type': 'application/json', ...init?.headers },
    });
    if (listRoute && MISSING_ROUTE.has(res.status))
      throw new HomeProblemError(
        notServed(`${method} ${base}${path}`, res.status),
        res.status,
        await problemOf(res),
      );
    if (res.status === 404) throw new HomeNotFoundError(notFound(`${base}${path}`));
    if (!res.ok) {
      const problem = await problemOf(res);
      const detail = (problem?.['detail'] ?? problem?.['title']) as string | undefined;
      throw new HomeProblemError(
        `${method} ${base}${path}: ${res.status}${detail ? ` ${detail}` : ''}`,
        res.status,
        problem,
      );
    }
    if (res.status === 204) return undefined as T;
    return (await res.json()) as T;
  }

  const post = (body?: unknown): RequestInit => ({
    method: 'POST',
    body: JSON.stringify(body ?? {}),
  });
  const conv = (id: string) => `/manager/conversations/${encodeURIComponent(id)}`;

  return {
    listConversations: async () =>
      (await call<ConversationList>('/manager/conversations', undefined, true)).items,
    getConversation: id => call<Conversation>(conv(id)),
    startConversation: req => call<Conversation>('/manager/conversations', post(req)),
    postTurn: (id, text) => call<Turn>(`${conv(id)}/turns`, post({ text })),
    markRead: (id, seq) =>
      call<undefined>(`${conv(id)}/read`, post(seq === undefined ? {} : { seq })),
    settleConversation: (id, note) =>
      call<ConversationSummary>(`${conv(id)}/settle`, post(note ? { note } : {})),
    reopenConversation: id => call<ConversationSummary>(`${conv(id)}/reopen`, post()),
    listInitiatives: async () =>
      (await call<InitiativeList>('/initiatives', undefined, true)).items,
    listSessions: () => opts.listSessions(),
    // FB-8: the conversation's open questions. A server without the route
    // says so (HomeQuestionsUnavailable, the strip's designed state) rather
    // than showing made-up questions.
    listConversationQuestions: async id => {
      try {
        const list = await call<{ items: FeedbackResponseItem[] }>(
          `${conv(id)}/feedback?status=pending`,
          undefined,
          true,
        );
        return (list?.items ?? []).filter(item => item.status === 'pending');
      } catch (error) {
        if (error instanceof HomeProblemError && MISSING_ROUTE.has(error.status)) {
          throw new HomeQuestionsUnavailable(
            format(t`This server cannot list a conversation's questions yet.`),
          );
        }
        throw error;
      }
    },
    answerQuestion: async (item, response) => {
      const body = await call<unknown>(
        `/tasks/${encodeURIComponent(item.taskId)}/feedback/${encodeURIComponent(item.id)}/respond`,
        post({ response }),
      );
      // A 200 with `accepted: false` is a refusal with the server's reason.
      assertDeliveryAccepted(body);
    },
  };
}
