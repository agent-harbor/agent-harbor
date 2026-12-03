/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The left sidebar's live services (WTA-AREQ4), the same for the home page and
 * the task page: the tree over the REST API with the sessions followed on the
 * session-lifecycle feed (OBS-M16) (never fixture data: a route the
 * server lacks is an error the sidebar shows), the app-wide history list, the
 * milestones of `GET /api/v1/tasks/{id}/milestones`, the session cards' reads
 * and actions (the dashboard's, `pages/dashboard/live-services.ts`), and the
 * router's navigation.
 */

import { useInbox } from '../../contexts/InboxContext';
import { isSignInRequired } from '../../lib/chat-history-access';
import { stepUpRequirement } from '../../lib/data-access';
import { apiClient } from '../../lib/api.js';
import { subscribeToSession } from '../../lib/sse-manager.js';
import { createAuthAwareFetch } from '../../lib/auth-redirect';
import { createLiveFleetPulseServices } from '../fleet-pulse/live-services';
import type { ExecutorSummaryService } from '../../services/executor-summary';
import {
  emptyHistoryFacets,
  normalizeHistoryFacets,
  type HistoryFacets,
} from '@agent-harbor/webui-shared/lib/history-completion';
import { POLL_HIDDEN_MS, POLL_IDLE_MS } from '../../lib/backed-off-poll';
import { browserCrossTab } from '../../lib/cross-tab-owner';
import {
  createSessionLifecycleFeed,
  type SessionLifecycleFeed,
} from '../../lib/session-lifecycle-feed';
import { sessionToTreeSession } from '../../pages/home/home-tree';
import { createRestHomeApi, type RestHomeApi } from '../../pages/home/rest-api';
import {
  HistoryReadRefused,
  type ChatHistorySessionItemDto,
  type ChatHistorySessionsResponseDto,
} from '../../pages/task-details/history-types';
import { createSessionListStore, type ListReadResult } from '../../state/session-list-store';
import type {
  ProgressTarget,
  SidebarUrlQuery,
  WorkspaceSidebarServices,
} from './workspace-sidebar-services';
import {
  campaignPlan,
  initiativePlan,
  planFromCounts,
  planFromMilestonesResponse,
  type ProgressPlan,
} from './workspace-tree';

/**
 * One home API per browser tab: `/home`, `/c/:id` and `/tasks/:id` are
 * separate routes that read the same conversations and tree.
 */
let sharedApi: RestHomeApi | undefined;

/** The REST home API (conversations, initiatives, sessions), shared by the home page and the sidebar. */
export function sharedHomeApi(): RestHomeApi {
  if (sharedApi) return sharedApi;
  const api = createRestHomeApi({
    fetch: createAuthAwareFetch(),
    listSessions: async () =>
      (await apiClient.listSessions({ perPage: 200 })).items.map(sessionToTreeSession),
  });
  // On the server every request would share it; build one per render there.
  if (typeof window !== 'undefined') sharedApi = api;
  return api;
}

/**
 * The session-lifecycle feed, one per browser tab and shared by the tabs
 * (OBS-M16): `GET /api/v1/session-lifecycle/events` through the REST client's
 * subscription. A hub reached over plain HTTP speaks HTTP/1.1, where a browser
 * keeps about six connections per origin across all its tabs, so one tab owns
 * the stream and relays it to the others (`lib/session-lifecycle-feed.ts`).
 */
let sharedLifecycle: SessionLifecycleFeed | undefined;

export function sharedLifecycleFeed(): SessionLifecycleFeed | undefined {
  if (typeof window === 'undefined' || typeof EventSource === 'undefined') return undefined;
  sharedLifecycle ??= createSessionLifecycleFeed({
    connect: (handlers, options) => apiClient.subscribeSessionLifecycle(handlers, options),
    crossTab: browserCrossTab(),
  });
  return sharedLifecycle;
}

/**
 * Lists history sessions. `params` are the structured parameters of
 * `GET /api/v1/chat-history/sessions` (§7.1 of
 * `specs/Encrypted-Chat-History-Database.md`), as `historyQueryToRestParams`
 * maps them from the search box's query; no `kind` means both kinds. A refusal
 * says whether the daemon wants a sign-in (SDS5) or a step-up (SDS6); a
 * refusal or a transport error leaves the last good list in the store.
 */
async function readChatHistorySessions(
  params: Record<string, string>,
): Promise<ListReadResult<ChatHistorySessionItemDto>> {
  if (typeof window === 'undefined' || typeof window.fetch !== 'function') {
    return { ok: true, items: [] };
  }
  try {
    const search = new URLSearchParams(params);
    const response = await window.fetch(`/api/v1/chat-history/sessions?${search.toString()}`);
    if (!response) return { ok: false, error: new TypeError('No response') };
    if (!response.ok) {
      return {
        ok: false,
        error: new HistoryReadRefused(
          response.status,
          await isSignInRequired(response),
          await stepUpRequirement(response),
        ),
      };
    }
    const data = (await response.json()) as ChatHistorySessionsResponseDto;
    return { ok: true, items: Array.isArray(data?.items) ? data.items : [] };
  } catch (error) {
    return { ok: false, error };
  }
}

/**
 * The history list, held for the whole app rather than per page (TDP-AREQ12,
 * TDP-AREQ14): a page that mounts finds the last list already here and paints
 * it on its first frame.
 */
const historyList = createSessionListStore(readChatHistorySessions);

/** Completion and advanced-search values (`GET /api/v1/chat-history/facets`). */
async function fetchChatHistoryFacets(): Promise<HistoryFacets> {
  if (typeof window === 'undefined' || typeof window.fetch !== 'function') {
    return emptyHistoryFacets();
  }
  try {
    const response = await window.fetch('/api/v1/chat-history/facets');
    if (!response || !response.ok) return emptyHistoryFacets();
    return normalizeHistoryFacets(await response.json());
  } catch {
    return emptyHistoryFacets();
  }
}

/**
 * A row's plan. A session's is its milestones file; a campaign's is the plan
 * file one of its sessions works through, else the counts of its record; an
 * initiative's is one milestone per campaign.
 */
async function liveMilestones(target: ProgressTarget): Promise<ProgressPlan> {
  switch (target.kind) {
    case 'session': {
      const plan = planFromMilestonesResponse(await apiClient.getTaskMilestones(target.session.id));
      if (plan) return plan;
      const progress = target.session.progress;
      return progress
        ? planFromCounts({ ...progress, running: target.session.status === 'running' })
        : { milestones: [] };
    }
    case 'campaign': {
      const first = target.campaign.sessions[0];
      if (first) {
        try {
          const plan = planFromMilestonesResponse(
            await apiClient.getTaskMilestones(first.id),
            target.campaign.planPath,
          );
          if (plan) return plan;
        } catch {
          // The record's counts below.
        }
      }
      return campaignPlan(target.campaign);
    }
    case 'initiative':
      return initiativePlan(target.initiative);
  }
}

/**
 * The page URL's `?q=` from the router's search parameters, for
 * `WorkspaceSidebarServices.urlQuery`.
 */
export function routerUrlQuery(
  searchParams: () => Record<string, string | string[] | undefined>,
  setSearchParams: (
    params: Record<string, string | undefined>,
    options?: { replace?: boolean },
  ) => void,
): SidebarUrlQuery {
  return {
    read: () => {
      const q = searchParams()['q'];
      return typeof q === 'string' ? q : '';
    },
    write: query => setSearchParams({ q: query === '' ? undefined : query }, { replace: true }),
  };
}

export function createLiveWorkspaceSidebarServices(
  navigate: (path: string) => void,
  urlQuery?: SidebarUrlQuery,
  executors?: ExecutorSummaryService,
): WorkspaceSidebarServices {
  const api = sharedHomeApi();
  const lifecycle = sharedLifecycleFeed();
  // The inbox's order (GET /api/v1/inbox) orders the Active branches. Read in
  // the route component, where the app's InboxContext is.
  const inbox = useInbox();
  return {
    tree: {
      listConversations: () => api.listConversations(),
      listInitiatives: () => api.listInitiatives(),
      listSessions: () => api.listSessions(),
      getSession: async id => sessionToTreeSession(await apiClient.getSession(id)),
    },
    ...(lifecycle ? { lifecycle } : {}),
    history: { list: historyList, facets: fetchChatHistoryFacets },
    milestones: liveMilestones,
    cards: {
      events: subscribeToSession,
      diffSession: id => apiClient.diffSession(id),
      createShare: request => apiClient.createAgentHarborFsShare(request),
      stop: async id => {
        await apiClient.stopSession(id);
      },
      cancel: id => apiClient.cancelSession(id),
    },
    navigate,
    fleet: createLiveFleetPulseServices(navigate, executors),
    // Conversations and initiatives have no feed: the slow backed-off poll.
    pollMs: POLL_IDLE_MS,
    pollHiddenMs: POLL_HIDDEN_MS,
    ...(inbox
      ? { inboxPriority: (id: string) => inbox.itemFor(id)?.effectivePriority ?? undefined }
      : {}),
    ...(urlQuery ? { urlQuery } : {}),
  };
}
