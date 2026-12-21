/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the home page's ViewModel may reach (specs/WebUI-Testing-Architecture.md,
 * WTA-AREQ3/4): the conversation and initiative reads and writes, navigation
 * and the changes sidebar. The live route builds them over the REST API with a
 * fixture for the routes the server does not have yet; a story or a test
 * supplies the fixture alone.
 */

import type { ChangesApi } from '../../components/changes-sidebar/changes-api';
import type { WorkspaceSidebarServices } from '../../components/sidebar/workspace-sidebar-services';
import type { NavSection } from '../../lib/nav-registry';
import type { ComposerAutocompleteService } from '@agent-harbor/webui-shared/viewmodel/autocomplete-vm';
import type { SessionSearchServices } from '@agent-harbor/webui-shared/lib/session-search-results';
import type { WorkspaceSwitcherServices } from '../../viewmodel/workspace-switcher-services';

import type {
  AccountLimitsEvent,
  AccountLimitsList,
  CreateTaskRequest,
  FeedbackResponseItem,
  FleetServer,
  HomeCapacitySnapshot,
  TaskResourceMetrics,
  WorkspaceFootprint,
} from '@agent-harbor/rest-client';
import type { SessionEventLike } from '@agent-harbor/webui-shared/lib/fleet-summary/home-capacity';
import type {
  LaunchCodingTaskSource,
  LaunchFleetSource,
} from '@agent-harbor/webui-shared/components/task-feed/draft/LaunchOptionsModal';
import type { ValidateScheduleFn } from '@agent-harbor/webui-shared/viewmodel/scheduling-vm';
import type { CreateScheduledTaskBody } from '@agent-harbor/webui-shared/viewmodel/scheduled-launch';

import type { Conversation, ConversationSummary, Initiative, TreeSession, Turn } from './types';

export interface StartConversationRequest {
  message: string;
  /** Defaults on the server to the message's first line. */
  title?: string;
}

/** ux-ledger proposal v1, § Manager conversations; initiatives are provisional. */
export interface HomeApi {
  /** `GET /api/v1/manager/conversations` (active, and settled not yet hidden). */
  listConversations(): Promise<ConversationSummary[]>;
  /** `GET /api/v1/manager/conversations/{id}`. */
  getConversation(id: string): Promise<Conversation>;
  /** `POST /api/v1/manager/conversations`. */
  startConversation(req: StartConversationRequest): Promise<Conversation>;
  /** `POST /api/v1/manager/conversations/{id}/turns`: the operator's message. */
  postTurn(id: string, text: string): Promise<Turn>;
  /** `POST /api/v1/manager/conversations/{id}/read`. */
  markRead(id: string, seq?: number): Promise<void>;
  /** `POST /api/v1/manager/conversations/{id}/settle`; a 409 names the AREQs that wait. */
  settleConversation(id: string, note?: string): Promise<ConversationSummary>;
  /** `POST /api/v1/manager/conversations/{id}/reopen`. */
  reopenConversation(id: string): Promise<ConversationSummary>;
  /** `GET /api/v1/initiatives`; the server's default is the active ones (a running or planned campaign). */
  listInitiatives(): Promise<Initiative[]>;
  /** `GET /api/v1/sessions`, as tree nodes. */
  listSessions(): Promise<TreeSession[]>;
  /**
   * `GET /api/v1/manager/conversations/{id}/feedback?status=pending`: the open
   * questions (feedback requests) of the conversation's forks, the strip at the
   * top of the centre column (FB-8, HOME-21). A server without the route answers
   * 404, which reads as {@link HomeQuestionsUnavailable}.
   */
  listConversationQuestions(id: string): Promise<FeedbackResponseItem[]>;
  /** `POST /api/v1/tasks/{taskId}/feedback/{id}/respond`: a question's answer. */
  answerQuestion(item: FeedbackResponseItem, response: unknown): Promise<void>;
}

/**
 * The Advanced Launch dialog's coding task (WHOME-AREQ4) and its Account, Fleet
 * and Scheduling sections (POP-29), over the real routes.
 */
export interface HomeLaunchServices {
  /** The agents (type and the version a launch names) and repositories; undefined until read. */
  catalog: () => { source: LaunchCodingTaskSource; versions: Record<string, string> } | undefined;
  /** The connected servers (Self-Hosted-Fleet M14); undefined until read. */
  fleet: () => LaunchFleetSource | undefined;
  /** `POST /api/v1/tasks`. */
  createTask: (request: CreateTaskRequest) => Promise<{ session_ids: string[] }>;
  /** `POST /api/v1/scheduled-tasks/validate-schedule`, the Scheduling preview. */
  validateSchedule: ValidateScheduleFn;
  /** `POST /api/v1/scheduled-tasks`; resolves to the created task. */
  createScheduledTask: (body: CreateScheduledTaskBody) => Promise<Record<string, unknown>>;
}

/**
 * Live fleet inventory & account-pool headroom reads for the new-conversation
 * page's right-hand Fleet sidebar (`HomeFleetSidebar`). Live activity, balance,
 * CPU load, and remedies are shared with the left sidebar's `FleetPulseVM` so
 * there is no duplicate SSE stream or poll.
 */
export interface HomeFleetServices {
  /** Connected fleet servers (`GET /api/v1/fleet/servers`). */
  listServers(): Promise<FleetServer[]>;
  /** Live subscription / account pool limits (`GET /api/v1/account-limits`). */
  listAccountLimits(): Promise<AccountLimitsList>;
  /** Optional SSE stream for live account limit updates (`GET /api/v1/account-limits/events`). */
  subscribeAccountLimits?: (
    onEvent: (event: AccountLimitsEvent) => void,
  ) => { close(): void } | undefined;
  /** Optional aggregated home capacity & cloud-fit snapshot (`GET /api/v1/fleet/home-capacity`). */
  getHomeCapacity?: () => Promise<HomeCapacitySnapshot>;
  /** Optional active workspace footprint override (for cloud-fit assessment). */
  workspaceFootprint?: () => WorkspaceFootprint | undefined;
  /** How often connected servers and account limits refresh while visible (ms); 0 never. */
  pollMs: number;
  /** The clock; default `Date.now`. */
  now?: () => number;
}

/** The changes sidebar's scope on this page (RS-AREQ10). */
export interface ChangesSidebarScope {
  kind: 'manager';
  /** The open conversation; absent on the new-conversation page. */
  conversationId?: string;
}

export interface HomeServices {
  api: HomeApi;
  /** The left sidebar's services, the same as the task page's. */
  sidebar: WorkspaceSidebarServices;
  /** Navigates; `state` rides in the history entry. */
  navigate: (path: string, state?: Record<string, unknown>) => void;
  /** How often the open conversation is re-read; 0 never (the sidebar polls on its own). */
  pollMs: number;
  /**
   * The composer's completion (WAC-AREQ6): production, the REST routes;
   * stories, the stand-in. Absent: no completion.
   */
  autocomplete?: ComposerAutocompleteService;
  /** Models the Advanced Launch Task dialog offers. */
  models?: () => string[];
  /**
   * The changes sidebar's reads and writes (the AREQ ledger, the Manager's
   * branches, the milestones they change); absent: the sidebar's placeholder.
   */
  changes?: ChangesApi;
  /**
   * Live fleet servers and account-pool headroom for the new-conversation page's
   * right-hand Fleet sidebar; absent: the sidebar still renders live FleetPulse
   * activity, CPU, balance and remedies from `sidebar.fleet`.
   */
  fleet?: HomeFleetServices;
  /**
   * A note the deployment puts on the page, e.g. that its ledger is a demo's
   * (`VITE_HOME_DEMO_NOTE`); absent: none.
   */
  notice?: string;
  /** The app menu's sections, as the task page's top bar shows them; absent: no menu. */
  menuSections?: () => NavSection[];
  /** The workspace switcher, the top bar's first crumb; absent: the default workspace alone. */
  workspaceSwitcher?: WorkspaceSwitcherServices;
  /**
   * The top bar search box's session search and the values it completes
   * (specs/Hub-Synced-Session-Search.md, HSS4): production, the REST routes;
   * stories, the stand-in. Absent: the box searches the tree's conversations
   * only.
   */
  search?: SessionSearchServices;
  /** A coding task's launch from the input (WHOME-AREQ4, POP-29); absent: not offered. */
  launch?: HomeLaunchServices;
  /**
   * Optional live SSE event stream for a backgrounded session launched from the
   * new-conversation page (HOME-52: live current activity per row).
   */
  subscribeSessionEvents?: (
    sessionId: string,
    onEvent: (event: SessionEventLike) => void,
  ) => { close(): void } | undefined;
  /**
   * Optional per-session CoW storage & CPU/RAM weight-shape metrics
   * (`GET /api/v1/sessions/{id}/resource-metrics`, HOME-53).
   */
  getSessionResourceMetrics?: (sessionId: string) => Promise<TaskResourceMetrics>;
}
