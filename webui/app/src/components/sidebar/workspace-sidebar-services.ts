/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the left sidebar's ViewModel may reach (specs/WebUI-Testing-
 * Architecture.md, WTA-AREQ3/4): the workspace tree's reads (conversations,
 * initiatives, sessions), the history search, the plans the progress popup
 * draws, what the dashboard's session cards reach once the sidebar is wide
 * enough to show them (WHOME-AREQ3), and navigation. The home page and the task page give their sidebar
 * the same services: production builds them in `live-services.ts`, Storybook
 * and tests in `stand-ins/sidebar.ts`.
 *
 * Types only.
 */

import type { SessionPriority } from '@agent-harbor/rest-client';
import type { HistoryFacets } from '@agent-harbor/webui-shared/lib/history-completion';

import type {
  SessionDiffRead,
  SessionEventsSubscribe,
  SessionShareCreate,
} from '../../contexts/SessionCardServicesContext';
import type { SessionLifecycleFeed } from '../../lib/session-lifecycle-feed';
import type { HomeApi } from '../../pages/home/services';
import type { TreeSession } from '../../pages/home/types';
import type { CampaignNode, InitiativeNode, SessionNode } from '../../pages/home/home-tree';
import type { ChatHistorySessionItemDto } from '../../pages/task-details/history-types';
import type { SessionListStore } from '../../state/session-list-store';
import type { FleetPulseServices } from '../fleet-pulse/fleet-pulse-services';
import type { ProgressPlan } from './workspace-tree';

/**
 * The tree's reads: `GET /api/v1/manager/conversations`, `/initiatives`,
 * `/sessions`, and one session (`GET /api/v1/sessions/{id}`) for a session the
 * lifecycle feed names that the tree does not hold yet. Without `getSession`
 * such a session re-reads the list.
 */
export type WorkspaceTreeApi = Pick<
  HomeApi,
  'listConversations' | 'listInitiatives' | 'listSessions'
> & {
  getSession?(id: string): Promise<TreeSession>;
};

/** A row whose progress pie opens the progress popup. */
export type ProgressTarget =
  | { kind: 'session'; session: SessionNode }
  | { kind: 'campaign'; campaign: CampaignNode }
  | { kind: 'initiative'; initiative: InitiativeNode };

/** The History group's search (specs/Encrypted-Chat-History-Database.md, the filter language). */
export interface SidebarHistoryServices {
  /**
   * The app-wide history list (coding sessions and chats), read with the
   * search box's query as `GET /api/v1/chat-history/sessions` parameters
   * (TDP-AREQ12, TDP-AREQ14): a refused read keeps the last good list.
   */
  list: SessionListStore<ChatHistorySessionItemDto>;
  /** Completion and advanced-search values (`GET /api/v1/chat-history/facets`). */
  facets(): Promise<HistoryFacets>;
}

/**
 * What the dashboard's session cards reach (the dashboard wires the same in
 * `pages/dashboard/live-services.ts`): the session's live events, a finished
 * session's change summary, the share dialog's links, and Stop and Cancel.
 */
export interface SidebarCardServices {
  /** The live session event subscription (one multiplexed SSE per session). */
  events: SessionEventsSubscribe;
  /** `GET /api/v1/sessions/{id}/diff`. */
  diffSession: SessionDiffRead;
  /** `POST /api/v1/agentharborfs/share`. */
  createShare: SessionShareCreate;
  /** `POST /api/v1/sessions/{id}/stop`. */
  stop(sessionId: string): Promise<void>;
  /** `DELETE /api/v1/sessions/{id}`. */
  cancel(sessionId: string): Promise<void>;
}

export interface WorkspaceSidebarServices {
  tree: WorkspaceTreeApi;
  history: SidebarHistoryServices;
  /** The session cards' reads and actions, at the widths that show cards. */
  cards: SidebarCardServices;
  /**
   * The plan a row's progress pie opens: a session's from
   * `GET /api/v1/tasks/{id}/milestones`, a campaign's or an initiative's from its
   * record in the tree.
   */
  milestones(target: ProgressTarget): Promise<ProgressPlan>;
  navigate(path: string): void;
  /**
   * The fleet pulse strip and dialog at the top row's left
   * (specs/Fleet-Balance/Fleet-Summary.md § WebUI presentation). Absent: the
   * row holds the + New button alone.
   */
  fleet?: FleetPulseServices;
  /**
   * The session-lifecycle feed (`GET /api/v1/session-lifecycle/events`,
   * OBS-M16): the sessions are read once on show, and on `resync`, and the
   * feed's changes are applied in place. Absent, or while it is down, the
   * sessions are polled with the other lists.
   */
  lifecycle?: SessionLifecycleFeed;
  /**
   * The slow poll's delay while the page is shown (the backed-off poll's idle
   * rate, `POLL_IDLE_MS`): conversations and initiatives always, the sessions
   * while the lifecycle feed is down. 0: read once on show, never polled.
   */
  pollMs: number;
  /** The slow poll's delay while the tab is hidden (it reads nothing then); default `POLL_HIDDEN_MS`. */
  pollHiddenMs?: number;
  /**
   * The inbox priority of a session waiting on the operator: the effective
   * priority of its item in the inbox's order (`GET /api/v1/inbox`, the
   * InboxContext), which orders the Active branches; reactive. Absent, or
   * `undefined` for a session: a session whose badge counts waiting requests
   * is taken at `normal`.
   */
  inboxPriority?: (sessionId: string) => SessionPriority | undefined;
  /** The clock that paces the Active branches' re-sorting and dates the History rows; default `Date.now`. */
  now?: () => number;
  /**
   * The search box's query mirrored in the page URL as `?q=`, so a filtered
   * history survives a reload, can be bookmarked and follows back/forward
   * (specs/Encrypted-Chat-History-Database.md, "Filter language and advanced
   * search in the history sidebar"). Absent: the query lives in the sidebar alone.
   */
  urlQuery?: SidebarUrlQuery;
}

/** The page URL's `?q=`. */
export interface SidebarUrlQuery {
  /** The `q` parameter now (`''` when absent); reactive. */
  read(): string;
  /** Replaces `q` in the current history entry (`''` removes it). */
  write(query: string): void;
}
