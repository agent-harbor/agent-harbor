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
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { createBrowserVoiceRecorder } from '../../lib/voice/audio-capture';
import { spendByModelFromSummary, type SessionModelsService } from './session-models';

import { usePlatform } from '../../contexts/PlatformContext';
import { stepUpRequirement } from '../../lib/data-access';
import { apiClient } from '../../lib/api.js';
import { createRestComposerAutocomplete } from '../../lib/composer-autocomplete';
import { createRestSessionSearchServices } from '@agent-harbor/webui-shared/lib/session-search-results';
import { createLiveWorkspaceSwitcherServices } from '../../lib/workspace-switcher-live';
import { subscribeToSession } from '../../lib/sse-manager.js';
import { detailWatchHandlers } from '@agent-harbor/webui-shared/viewmodel/watch-stream-vm';
import { createSessionLinkDirectoryStore } from '../../state/session-link-directory-store';
import {
  readCenterViewPreference,
  writeCenterViewPreference,
} from '../../viewmodel/center-view-vm';
import type { ChatHistorySessionDetailDto } from './history-types';
import {
  createLiveWorkspaceSidebarServices,
  routerUrlQuery,
} from '../../components/sidebar/live-services';
import type { TaskDetailsServices } from './services';
import type { ChangesApi } from '../../components/changes-sidebar/changes-api';
import {
  createLiveChangesApi,
  withReviewRecordFallback,
} from '../../components/changes-sidebar/changes-client';
import { withMilestoneReviews } from '../../components/changes-sidebar/milestone-review';
import type { StepUpRequirement } from '../../lib/data-access';
import { createApiLlmTrafficServices } from '../../components/llm-traffic/llm-traffic-services';

/**
 * The model service in production. The hub has no route yet that lists the
 * models of an agent software or switches a live session's model
 * (specs/Agent-Session-Supervision.md names `POST /api/v1/sessions/{id}/model`
 * and the restart-backed transition; neither is served), so it says it lists
 * none and the model is plain text; the spend per model is the usage
 * summary's until a route serves the sub-agents' split.
 */
export function createLiveSessionModels(): SessionModelsService {
  // Their messages are the model dialog's error (`createModelSwitchVM`).
  const unavailable = () =>
    Promise.reject(new Error(format(t`This server cannot change a session's model yet`)));
  return {
    // No route lists the models yet: the model is plain text, not a dialog.
    available: () => false,
    catalog: () => Promise.reject(new Error(format(t`This server does not list the models yet`))),
    switchModel: unavailable,
    switchAgent: unavailable,
    // The per-model table from the usage summary, the cost popup's own source.
    spendByModel: async sessionId =>
      spendByModelFromSummary(await apiClient.getSessionUsageSummary(sessionId)),
  };
}

/**
 * The sessions terminal links may name (specs/WebUI-Terminal-Links.md
 * § "Session directory"), held for the whole app like the sidebar's list, so
 * a navigation between task pages keeps what was read.
 */
const terminalLinkDirectory = createSessionLinkDirectoryStore({
  listSessions: async () => (await apiClient.listSessions({ perPage: 200 })).items,
});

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
    // The composer's completion over the REST routes (WAC-AREQ6).
    autocomplete: createRestComposerAutocomplete(apiClient),
    // The top bar search box's session search and values (HSS4).
    search: createRestSessionSearchServices(apiClient),
    events: subscribeToSession,
    history: { detail: fetchChatHistorySessionDetail },
    // The left sidebar, built as the home page builds it.
    // Its history search is mirrored in `?q=`.
    sidebar: createLiveWorkspaceSidebarServices(
      path => navigate(path),
      routerUrlQuery(
        () => searchParams as Record<string, string | string[] | undefined>,
        (next, options) => setSearchParams(next, options),
      ),
    ),
    terminalLinkDirectory,
    voice: createBrowserVoiceRecorder(),
    models: createLiveSessionModels(),
    // The LLM view and the view switch's availability check: the REST routes.
    llmTraffic: createApiLlmTrafficServices(apiClient),
    subprocesses: {
      wsUrl: (sessionId, commandId, opts) =>
        apiClient.getSubprocessTerminalWsUrl(sessionId, commandId, opts),
      interrupt: async (sessionId, commandId) => {
        // Ctrl+C (0x03) encoded as base64.
        await apiClient.sendCommandKeys(sessionId, commandId, 'Aw==');
      },
      handBack: async (sessionId, commandId) => {
        await apiClient.handBackCommand(sessionId, commandId);
      },
      kill: async (sessionId, commandId) => {
        await apiClient.killCommand(sessionId, commandId);
      },
    },
    clipboard: {
      writeText: async text => {
        if (typeof navigator === 'undefined' || !navigator.clipboard) {
          throw new Error('clipboard unavailable');
        }
        await navigator.clipboard.writeText(text);
      },
    },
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
        // The status row's stream is the session's `detail` watch level (REST-Service/API.md
        // § Session watch streams); the adapter maps its frames to the summary handlers.
        const source = apiClient.subscribeToSessionWatch(
          sessionId,
          'detail',
          detailWatchHandlers(handlers),
        );
        return () => source.close();
      },
    },
    contextBreakdown: {
      fetchBreakdown: (sessionId, query) => apiClient.getContextBreakdown(sessionId, query),
      now: () => Date.now(),
    },
    account: {
      listAccountLimits: () => apiClient.listAccountLimits(),
      getAccountPicker: query => apiClient.getAccountPicker(query),
      postAccountSwitch: (sessionId, request) => apiClient.postAccountSwitch(sessionId, request),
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
export function createLiveTaskChangesApi(): ChangesApi {
  return withMilestoneReviews(withReviewRecordFallback(createLiveChangesApi()), {
    milestoneFiles: async sessionId =>
      (await apiClient.getTaskMilestones(sessionId)).files.map(file => file.path),
    read: async (sessionId, path) => (await apiClient.readSessionFile(sessionId, path)).blob.text(),
  });
}
