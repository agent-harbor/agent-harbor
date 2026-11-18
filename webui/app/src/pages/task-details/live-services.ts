/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The live implementation of the task details page services (WTA-AREQ4): the
 * only module that connects the page ViewModel to the REST client, the SSE
 * manager, the browser and the router. The route obtains it through
 * `useTaskDetailsServices`; Storybook and tests provide a fake instead.
 */

import { useNavigate, useParams, useSearchParams } from '@solidjs/router';

import { usePlatform } from '../../contexts/PlatformContext';
import { isSignInRequired } from '../../lib/chat-history-access';
import { stepUpRequirement } from '../../lib/data-access';
import { apiClient } from '../../lib/api.js';
import { createLiveWorkspaceSwitcherServices } from '../../lib/workspace-switcher-live';
import { subscribeToSession } from '../../lib/sse-manager.js';
import {
  emptyHistoryFacets,
  normalizeHistoryFacets,
  type HistoryFacets,
} from '@agent-harbor/webui-shared/lib/history-completion';
import { createSessionListStore, type ListReadResult } from '../../state/session-list-store';
import { createSessionLinkDirectoryStore } from '../../state/session-link-directory-store';
import {
  readCenterViewPreference,
  writeCenterViewPreference,
} from '../../viewmodel/center-view-vm';
import {
  HistoryReadRefused,
  type ChatHistorySessionDetailDto,
  type ChatHistorySessionItemDto,
  type ChatHistorySessionsResponseDto,
} from './history-types';
import type { TaskDetailsServices } from './services';
import type { ChangesApi } from '../../components/changes-sidebar/changes-api';
import {
  createLiveChangesApi,
  withReviewRecordFallback,
} from '../../components/changes-sidebar/changes-client';
import { withMilestoneReviews } from '../../components/changes-sidebar/milestone-review';
import type { StepUpRequirement } from '../../lib/data-access';

/**
 * Lists sidebar sessions. `params` are the structured parameters of
 * `GET /api/v1/chat-history/sessions` (§7.1 of
 * `specs/Encrypted-Chat-History-Database.md`), as `historyQueryToRestParams`
 * maps them from the search box's query; no `kind` means both kinds.
 *
 * `signInRequired` is set when the daemon refused the request because this
 * WebUI has not signed in (SDS5), so the sidebar can say so instead of
 * showing an empty history. `stepUp` is set when the daemon asks for a
 * step-up before it serves more history (SDS6), so the page can prompt.
 */
/**
 * The result of one history read for the sidebar's list store. Success carries
 * the items (an empty list is a real answer); a refusal or a transport error
 * carries the failure, so the store keeps the last good list.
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
 * The sidebar's list, held for the whole app rather than per page (TDP-AREQ12,
 * TDP-AREQ14): a page that mounts finds the last list already here and paints
 * it on its first frame, instead of starting from empty and waiting for a read
 * that the next navigation may abort.
 */
const sidebarSessionList = createSessionListStore(readChatHistorySessions);

/**
 * The sessions terminal links may name (specs/WebUI-Terminal-Links.md
 * § "Session directory"), held for the whole app like the sidebar's list, so
 * a navigation between task pages keeps what was read.
 */
const terminalLinkDirectory = createSessionLinkDirectoryStore({
  listSessions: async () => (await apiClient.listSessions({ perPage: 200 })).items,
});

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
 * The transcript of `sessionId`, or `null`; `stepUp` is set when the daemon
 * asks for a step-up before it serves it (SDS6).
 */
async function fetchChatHistorySessionDetail(
  sessionId: string,
): Promise<{ detail: ChatHistorySessionDetailDto | null; stepUp: StepUpRequirement | null }> {
  const none = { detail: null, stepUp: null };
  if (typeof window === 'undefined' || typeof window.fetch !== 'function') {
    return none;
  }
  try {
    const response = await window.fetch(
      `/api/v1/chat-history/sessions/${encodeURIComponent(sessionId)}`,
    );
    if (!response) return none;
    if (!response.ok) return { detail: null, stepUp: await stepUpRequirement(response) };
    const data = (await response.json()) as ChatHistorySessionDetailDto;
    return { detail: data && typeof data.id === 'string' ? data : null, stepUp: null };
  } catch {
    return none;
  }
}

/** The services the production page uses. Call it inside the route component (it uses router hooks). */
export function createLiveTaskDetailsServices(): TaskDetailsServices {
  const params = useParams();
  const navigate = useNavigate();
  const [searchParams, setSearchParams] = useSearchParams();
  const { capabilities, webSession } = usePlatform();
  return {
    api: apiClient,
    events: subscribeToSession,
    history: { facets: fetchChatHistoryFacets, detail: fetchChatHistorySessionDetail },
    sessionList: sidebarSessionList,
    terminalLinkDirectory,
    preferences: {
      readCenterView: () => readCenterViewPreference(),
      writeCenterView: view => writeCenterViewPreference(view),
    },
    statusChips: {
      readShowRealCost: async () => (await apiClient.getUserPreferences()).show_real_cost,
      writeShowRealCost: async value => {
        await apiClient.updateUserPreferences({ show_real_cost: value });
      },
      openStream: (sessionId, handlers) => {
        const source = apiClient.subscribeToSessionUsageSummary(sessionId, handlers);
        return () => source.close();
      },
    },
    contextBreakdown: {
      fetchBreakdown: (sessionId, query) => apiClient.getContextBreakdown(sessionId, query),
      now: () => Date.now(),
    },
    router: {
      routeId: () => params['id'],
      navigate: path => navigate(path),
      searchParams: () => searchParams as Record<string, string | string[] | undefined>,
      setSearchParams: (next, options) => setSearchParams(next, options),
    },
    platform: { capabilities, signedInToHub: () => webSession() !== null },
    workspaceSwitcher: createLiveWorkspaceSwitcherServices(),
    changes: createLiveTaskChangesApi(),
  };
}

/**
 * The right sidebar's service (Task-Details-Review-Sidebar.md RS-AREQ9..14):
 * the ledger and the branch's changes over REST (the review record when the
 * session route answers 404), and the milestones the branch changes read
 * through the session file route for the Tests and Implementation Details tabs.
 */
function createLiveTaskChangesApi(): ChangesApi {
  return withMilestoneReviews(withReviewRecordFallback(createLiveChangesApi()), {
    milestoneFiles: async sessionId =>
      (await apiClient.getTaskMilestones(sessionId)).files.map(file => file.path),
    read: async (sessionId, path) => (await apiClient.readSessionFile(sessionId, path)).blob.text(),
  });
}
