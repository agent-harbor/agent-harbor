/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Task Details Page
 *
 * Displays a session's details including modified files, agent activity,
 * and file diffs. The connected timeline component owns activity SSE events,
 * while this route subscribes only to modified-file SSE events needed by the
 * files panel, falling back to REST API diff data for completed sessions.
 *
 * **M0.5 Integration**:
 * - `ActivityTimeline` owns `useActivityTimeline` for the center panel.
 * - `useModifiedFiles` powers the ModifiedFiles panel and file diffs.
 *
 * **M3 Integration**: Feedback badge and inline response panel. Pending
 * feedback is fetched via the REST client and shown as an amber badge in
 * the header area. Clicking the badge toggles an inline FeedbackResponse
 * form above the ModifiedFiles panel.
 *
 * **M9 Integration**: The diff is fetched through snapshot-backed session or
 * branch endpoints and parsed into per-file chunks. A `TaskDiffSummary`
 * component shows a compact stat bar above the diff view area.
 *
 * **M5 Integration**: The `useTokenUsage` hook subscribes to TurnComplete
 * SSE events, accumulates token counts, and publishes snapshots to the
 * TokenUsageContext so the Footer can display context window usage.
 *
 * **M5 Semantic Search**: A search toggle button in the header bar opens
 * the SemanticSearchPanel overlay. The panel fetches index status on mount
 * and performs debounced semantic search against the workspace path derived
 * from the diff data response.
 *
 * The SSE manager deduplicates connections, so all hooks share a single
 * EventSource per session.
 */

import { answerOwnedQuestion } from '../../../lib/answer-owned-question';
import { SIGN_IN_COMMAND, isSignInRequired } from '../../../lib/chat-history-access';
import { type StepUpRequirement, stepUpRequirement } from '../../../lib/data-access';
import { StepUpPrompt } from '../../../components/data-access/StepUpPrompt';
import { formatLastActivity, sortByLastActivity } from '../../../lib/chat-history-time';
import {
  Show,
  For,
  Suspense,
  createSignal,
  createMemo,
  createResource,
  createEffect,
  on,
  untrack,
  onCleanup,
  onMount,
  type JSX,
} from 'solid-js';
import { useNavigate, useParams, useSearchParams } from '@solidjs/router';
import {
  historyQueryToRestParams,
  parseHistoryQuery,
} from '@agent-harbor/webui-shared/lib/history-query';
import {
  emptyHistoryFacets,
  normalizeHistoryFacets,
  type HistoryFacets,
} from '@agent-harbor/webui-shared/lib/history-completion';
import {
  addHistoryQueryFilterValue,
  historyQueryAdmitsLocalCodingSession,
} from '@agent-harbor/webui-shared/lib/history-query-edit';
import { isServer } from 'solid-js/web';
import { isTerminalStatus } from '@agent-harbor/sse-client';
import { isLinkSpansEvent } from '@agent-harbor/rest-client';
import { normalizeLinkSpans } from '@agent-harbor/webui-shared/lib/linkify';
import {
  SPAN_TERMINAL,
  type LinkSpan,
  type LinkTarget,
} from '@agent-harbor/webui-shared/lib/hit-test';
import {
  sessionFsSnapshotsToBrowserSnapshots,
  sessionFsSnapshotsToProviderStatus,
  agentHarborFsBranchesToBrowserBranches,
} from '@agent-harbor/webui-shared/viewmodel/snapshot-vm';
import { subscribeToSession } from '../../../lib/sse-manager.js';

import { useBreadcrumbs } from '../../../contexts/BreadcrumbContext';
import { usePlatform } from '../../../contexts/PlatformContext';
import { apiClient, ApiClientError } from '../../../lib/api.js';
import { createSessionListStore, type ListReadResult } from '../../../state/session-list-store';
import { staleMessage } from '../../../viewmodel/session-list-state-vm';
import type { ModifiedFile } from '../../../components/task-details/file-types';
import { createFileLinkOpener, type OpenedReadonlyFile } from '../../../lib/file-link-opener';
import { terminalLinkLookups } from '../../../lib/terminal-link-rest';
import { TerminalLinkResolver } from '../../../lib/terminal-smart-links';
import { createSessionLinkDirectoryStore } from '../../../state/session-link-directory-store';
import { OpenedFileReadonly } from '../../../components/task-details/OpenedFileReadonly';
import { ModifiedFiles } from '../../../components/task-details/ModifiedFiles';
import { ActivityTimeline } from '../../../components/task-details/ActivityTimeline';
import {
  TerminalPanel,
  sessionPtyUrlFromEventsUrl,
  type TerminalGridSize,
} from '../../../components/task-details/TerminalPanel';
import { InboxItemStrip } from '../../../components/task-details/InboxItemStrip';
import { computeTerminalViewLayout, type CellMetrics } from '../../../lib/terminal-layout';
import { InstructionsCard } from '../../../components/task-details/InstructionsCard';
import { FileDiff, type FilePreviewState } from '../../../components/task-details/FileDiff';
import { TaskDiffSummary } from '../../../components/task-details/TaskDiffSummary';
import { MilestoneDetailView } from '../../../components/task-details/MilestoneProgress';
import { FeedbackBadge } from '../../../components/task-details/FeedbackBadge';
import { FeedbackResponse } from '../../../components/task-details/FeedbackResponse';
import { SemanticSearchPanel } from '../../../components/task-details/SemanticSearchPanel';
import { ContextFilesPanel } from '../../../components/task-details/ContextFilesPanel';
import { SessionBreadcrumbs } from '../../../components/task-details/SessionBreadcrumbs';
import {
  ShareControl,
  sharingPolicyFromCapabilities,
} from '../../../components/task-details/ShareControl';
import { ManagerPopupHeader } from '../../../components/task-details/ManagerPopupHeader';
import { SessionTimelineScrubber } from '../../../components/task-details/SessionTimelineScrubber';
import { OpenInIdeButton } from '../../../components/task-details/OpenInIdeButton';
import { SnapshotBrowser } from '../../../components/task-details/SnapshotBrowser';
import { TaskHealthChips } from '../../../components/task-details/TaskHealthChips';
import {
  countPreventedHaltEvents,
  deriveTaskHealthChips,
  type HealthChipNavIntent,
  type PreventedHaltSourceEvent,
} from '../../../viewmodel/task-health-chips-vm';
import { StartingPointSummary } from '../../../components/task-details/StartingPointSummary';
import { ContextReconstructionHint } from '../../../components/task-details/ContextReconstructionHint';
import { StartingPointMaintenanceStatus } from '../../../components/task-details/StartingPointMaintenanceStatus';
import { StartingPointImageGcStatus } from '../../../components/task-details/StartingPointImageGcStatus';
import {
  TaskDetailsShell,
  TaskDetailsSidebarToggleButton,
} from '../../../components/task-details/TaskDetailsShell';
import {
  TaskListItem,
  type TaskListItemProps,
} from '../../../components/task-details/TaskListItem';
import { HistorySearch } from '../../../components/task-details/HistorySearch';
import { useModifiedFiles } from '../../../hooks/useModifiedFiles';
import { useContextFiles } from '../../../hooks/useContextFiles';
import { useTokenUsage } from '../../../hooks/useTokenUsage';
import { useManagerFollowup } from '../../../hooks/useManagerFollowup';
import { fileInspectionEmptyState } from '../../../lib/session-inspection-errors';
import { timelineMomentsToSessionEvents } from '../../../lib/session-timeline-events';
import { useSudoApprovals } from '../../../hooks/useSudoApprovals';
import { SudoApprovalCard } from '../../../components/task-details/cards/SudoApprovalCard';
import { useDomainApprovals } from '../../../hooks/useDomainApprovals';
import { DomainApprovalCard } from '../../../components/task-details/cards/DomainApprovalCard';
import { useSuggestions } from '../../../hooks/useSuggestions';
import { SuggestionCard } from '../../../components/task-details/cards/SuggestionCard';
import { useLoginRequests } from '../../../hooks/useLoginRequests';
import { LoginRequiredCard } from '../../../components/task-details/cards/LoginRequiredCard';
import type { StatusFilter } from '../../../viewmodel/modified-files-vm';
import { TaskDetailsLayoutVM } from '../../../viewmodel/task-details-layout-vm';
import {
  centerViewFor,
  readCenterViewPreference,
  sessionHasTerminal,
  writeCenterViewPreference,
  type CenterView,
} from '../../../viewmodel/center-view-vm';
import type { DiffSummaryStats } from '../../../viewmodel/task-diff-summary-vm';
import { MilestoneProgressVM } from '../../../viewmodel/milestone-progress-vm';
import type { SessionTimeline as ScrubberTimeline } from '../../../viewmodel/timeline-vm';
import type {
  FeedbackResponseItem,
  ConversationExportDownloadFormat,
  AgentHarborFsBranchInfo,
  AgentHarborFsBranchDiffResponse,
  SessionDiffResponse,
  SessionFileMetadata,
  SemanticSearchStatusResponse,
  SessionEvent,
  SnapshotDiffFileStat,
  SnapshotDiffResponse,
  SessionTimelineResponse,
  SessionFsSnapshot,
  SessionSnapshotFootprint,
  SessionStatus,
  TaskSessionsResponse,
} from '../../../lib/api';
import type { SessionInfo } from '../../../viewmodel/session-breadcrumbs-vm';
import { buildSessionGraph } from '../../../viewmodel/session-breadcrumbs-vm';
import {
  buildStandaloneSessionDagFromSessionList,
  resolveSelectedLeafSessionId,
} from '../../../viewmodel/task-details-session-resolution-vm';
import { buildTaskDetailsStartingPointSummary } from '../../../viewmodel/task-details-starting-point-summary-vm';
import { buildTaskDetailsContextReconstructionHint } from '../../../viewmodel/task-details-context-reconstruction-vm';
import { buildTaskDetailsStartingPointMaintenanceStatus } from '../../../viewmodel/task-details-starting-point-maintenance-vm';
import { buildTaskDetailsStartingPointImageGcStatus } from '../../../viewmodel/task-details-starting-point-image-gc-vm';
import {
  isTaskDetailsRouteResolving,
  resolveTaskScopedRouteId,
} from '../../../viewmodel/task-details-task-scope-vm';
import { getRepoName, promptDisplayTitle } from '../../../viewmodel/session-card-vm';
import { Markdown } from '../../../components/markdown/Markdown';
import { CitationChips } from '../../../components/markdown/CitationChips';
import {
  buildTaskDetailsRouteBreadcrumbLabels,
  buildTaskDetailsSessionOptionLabel,
} from '../../../viewmodel/task-details-route-breadcrumbs-vm';

type SnapshotBackedDiffResponse =
  | SnapshotDiffResponse
  | AgentHarborFsBranchDiffResponse
  | SessionDiffResponse;
type SessionFileDiffState = {
  diff?: string | undefined;
  loading?: boolean | undefined;
  error?: string | undefined;
};
type RouteTaskSession = TaskSessionsResponse['sessions'][number] & {
  agent?: string | null;
};

type TaskHistoryStatus = TaskListItemProps['status'];

function taskSessionRoleTitle(role: string | null | undefined, index: number): string {
  switch (role) {
    case 'startup':
      return 'Startup session';
    case 'implementation':
      return 'Implementation session';
    case 'continuation':
      return 'Continuation session';
    default:
      return role || `Session ${index + 1}`;
  }
}

function taskSessionDisplayTitle(
  session: Pick<RouteTaskSession, 'prompt' | 'role'>,
  index: number,
  maxLength = 90,
): string {
  const fallback = taskSessionRoleTitle(session.role, index);
  const title = promptDisplayTitle(session.prompt, fallback, maxLength);
  return title.trim().toLowerCase() === 'unknown task' ? fallback : title;
}

function toTaskHistoryStatus(status: string | undefined): TaskHistoryStatus {
  switch (status) {
    case 'running':
    case 'completed':
    case 'failed':
    case 'queued':
    case 'paused':
    case 'stopping':
    case 'cancelled':
    case 'provisioning':
      return status;
    case 'stopped':
    case 'pausing':
    case 'resuming':
      return 'paused';
    // The work ended. `completed` is the nearest history status that is not a
    // claim about HOW it ended; `queued` would put an ended run back at the
    // start of the list.
    case 'finished':
    case 'reclaimed':
      return 'completed';
    default:
      return 'queued';
  }
}

/**
 * Whether a session is in a terminal state (Session-Sharing M7: a completed
 * session may only be shared View-only, with the run-ended note).
 */
function isSessionCompleted(status: string | undefined): boolean {
  return (
    status === 'completed' ||
    status === 'failed' ||
    status === 'cancelled' ||
    status === 'stopped' ||
    status === 'finished' ||
    status === 'reclaimed'
  );
}

function toSessionStatus(status: string | undefined): SessionStatus | undefined {
  switch (status) {
    case 'queued':
    case 'provisioning':
    case 'running':
    case 'pausing':
    case 'paused':
    case 'resuming':
    case 'stopping':
    case 'stopped':
    case 'completed':
    case 'failed':
    case 'cancelled':
    case 'finished':
    case 'reclaimed':
      return status;
    default:
      return undefined;
  }
}

function toSessionMomentId(cardId: string | undefined): string | undefined {
  if (!cardId) return undefined;
  return cardId.startsWith('card-') ? `moment-${cardId.slice('card-'.length)}` : cardId;
}

function formatAgentLabel(agent: string | null | undefined): string | undefined {
  const normalized = agent?.trim();
  if (!normalized) return undefined;
  return normalized
    .split(/[-_\s]+/)
    .filter(Boolean)
    .map(part => part.charAt(0).toUpperCase() + part.slice(1))
    .join(' ');
}

function formatSessionAgentLabel(agent: unknown): string | undefined {
  if (!agent || typeof agent !== 'object') return undefined;
  const candidate = agent as {
    type?: unknown;
    agent?: {
      software?: unknown;
    };
  };
  if (typeof candidate.type === 'string') {
    return formatAgentLabel(candidate.type);
  }
  if (typeof candidate.agent?.software === 'string') {
    return formatAgentLabel(candidate.agent.software);
  }
  return undefined;
}

/**
 * The provider name of a session's agent, lower-cased as the history filter
 * language spells it (`claude`, `codex`), from either an agent string or an
 * agent object (`{ type }` or `{ agent: { software } }`).
 */
function sessionAgentProvider(agent: unknown): string | undefined {
  if (typeof agent === 'string') return agent.trim().toLowerCase() || undefined;
  if (!agent || typeof agent !== 'object') return undefined;
  const candidate = agent as { type?: unknown; agent?: { software?: unknown } };
  const raw =
    typeof candidate.type === 'string'
      ? candidate.type
      : typeof candidate.agent?.software === 'string'
        ? candidate.agent.software
        : undefined;
  return raw?.trim().toLowerCase() || undefined;
}

function taskSessionAgent(session: TaskSessionsResponse['sessions'][number]): string | undefined {
  const agent = (session as RouteTaskSession).agent;
  return typeof agent === 'string' ? agent : undefined;
}

function ExportButton(props: {
  label: string;
  testId: string;
  busy: boolean;
  disabled: boolean;
  onClick: () => void;
}): JSX.Element {
  return (
    <button
      onClick={props.onClick}
      disabled={props.disabled}
      class="inline-flex items-center gap-1 rounded border border-bdr px-2 py-1 text-xs text-secondary transition-colors duration-200 hover:border-cyan-500/50 hover:text-brand disabled:cursor-not-allowed disabled:opacity-50"
      data-testid={props.testId}
    >
      <Show
        when={!props.busy}
        fallback={
          <svg class="h-3.5 w-3.5 animate-spin" fill="none" viewBox="0 0 24 24" aria-hidden="true">
            <circle
              class="opacity-25"
              cx="12"
              cy="12"
              r="10"
              stroke="currentColor"
              stroke-width="4"
            />
            <path
              class="opacity-75"
              fill="currentColor"
              d="M4 12a8 8 0 018-8V0C5.373 0 0 5.373 0 12h4z"
            />
          </svg>
        }
      >
        <svg class="h-3.5 w-3.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M4 16v1a3 3 0 003 3h10a3 3 0 003-3v-1m-4-4l-4 4m0 0l-4-4m4 4V4"
          />
        </svg>
      </Show>
      <span>{props.label}</span>
    </button>
  );
}

function TaskDetailsLoadingState(props: { taskId?: string | undefined }): JSX.Element {
  return (
    <div
      class="flex h-full min-h-screen min-w-0 flex-col bg-surface-page"
      data-testid="task-details-loading"
    >
      <div
        class="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-2 border-b border-bdr bg-surface-card px-3 py-2 sm:px-4"
        data-testid="task-details-loading-header"
      >
        <span class="size-4 flex-shrink-0 animate-spin rounded-full border-2 border-bdr border-t-brand" />
        <div class="min-w-0 flex-1">
          <div class="text-xs font-medium text-secondary">Loading task details</div>
          <div class="truncate font-mono text-[11px] text-muted">{props.taskId ?? 'task'}</div>
        </div>
        <div class="hidden flex-shrink-0 items-center gap-2 sm:flex" aria-hidden="true">
          <span class="h-6 w-28 rounded bg-surface-hover" />
          <span class="h-6 w-24 rounded bg-surface-hover" />
        </div>
      </div>

      <div
        class="grid min-h-0 flex-1 grid-cols-1 overflow-hidden md:grid-cols-[15rem_minmax(0,1fr)] xl:grid-cols-[15rem_minmax(0,1fr)_20rem]"
        aria-hidden="true"
      >
        <aside class="hidden min-h-0 border-r border-bdr bg-surface-card md:block">
          <div class="space-y-2 p-3">
            <div class="h-8 rounded bg-surface-hover" />
            <div class="h-12 rounded border border-bdr-subtle bg-surface-page" />
            <div class="h-12 rounded border border-bdr-subtle bg-surface-page" />
          </div>
        </aside>
        <main class="min-h-0 overflow-hidden">
          <div class="space-y-3 p-3">
            <div class="h-20 rounded border border-bdr-subtle bg-surface-card" />
            <div class="h-24 rounded border border-bdr-subtle bg-surface-card" />
            <div class="h-24 rounded border border-bdr-subtle bg-surface-card" />
          </div>
        </main>
        <aside class="hidden min-h-0 border-l border-bdr bg-surface-card xl:block">
          <div class="space-y-2 p-3">
            <div class="h-9 rounded bg-surface-hover" />
            <div class="h-16 rounded border border-bdr-subtle bg-surface-page" />
            <div class="h-16 rounded border border-bdr-subtle bg-surface-page" />
          </div>
        </aside>
      </div>
    </div>
  );
}

function TaskDetailsNotFoundState(): JSX.Element {
  return (
    <div class="flex min-h-screen items-center justify-center bg-surface-page">
      <div class="text-center">
        <h2 class="mb-2 text-xl font-semibold text-heading">Task not found</h2>
        <p class="text-secondary">The requested task could not be loaded.</p>
      </div>
    </div>
  );
}

function describeApiError(error: unknown, fallback: string): string {
  if (error instanceof ApiClientError) {
    return error.apiError?.detail ?? error.message;
  }
  if (error instanceof Error) {
    return error.message;
  }
  return fallback;
}

// The route gates resource sources on `clientMounted`, so the server render
// never calls browser-only REST endpoints. Do not use `ssrLoadFrom: 'initial'`
// here: in CSR dogfood runs that marks resources as initialized from an empty
// value and the task/session lookups never fire, leaving the page in the
// loading fallback.
const clientOnlyResourceOptions = {};

/**
 * Route entry point whose only job is to own a Suspense boundary.
 *
 * `app.tsx` wraps the router root in a bare `<Suspense>` with NO fallback,
 * which in Solid renders *nothing* while any registered resource is in
 * flight. `createResource` registers with the Suspense context that is
 * active at *creation* time — i.e. the enclosing component body — so a
 * `<Suspense>` returned from inside `TaskDetailsPageInner`'s JSX is a
 * *descendant* of that registration and cannot catch it. The boundary has to
 * be an ancestor of the component that creates the resources, which is what
 * this wrapper provides.
 *
 * Without it the whole app blanked — navbar, footer and this route's own
 * `TaskDetailsLoadingState` alike — while `GET /sessions/{id}` was pending.
 * Measured from a Playwright trace: with that request held for 9.2s the page
 * stayed completely blank for the entire window (screencast frames stop and
 * only resume after the response lands) and neither `task-details-loading`
 * nor "Task not found" ever entered the DOM.
 *
 * Spec: `specs/WebUI-PRD.md` expects a loading state while the task
 * resolves, not a blank page.
 */
export interface ChatHistorySessionItemDto {
  id: string;
  sessionKind: 'coding' | 'chat';
  provider: string;
  accountEmail?: string | null;
  profileName?: string | null;
  externalId: string;
  title: string;
  model?: string | null;
  createdAt: string;
  updatedAt: string;
  turnCount: number;
  sourceUrl?: string | null;
  recordingPath?: string | null;
  encryptedAtRest: boolean;
  snippet?: string | null;
  score?: number | null;
}

export interface ChatHistorySessionsResponseDto {
  items: ChatHistorySessionItemDto[];
  total: number;
}

export interface ChatHistoryTurnDto {
  turnIndex: number;
  role: string;
  content: string;
  timestamp?: string | null;
  model?: string | null;
  /**
   * Structured sources the turn cites (url, title, cited span / marker).
   * Untrusted and loosely typed on purpose: `CitationChips` validates it.
   */
  citations?: unknown;
}

export interface ChatHistorySessionDetailDto {
  id: string;
  sessionKind: 'coding' | 'chat';
  provider: string;
  accountEmail?: string | null;
  profileName?: string | null;
  externalId: string;
  title: string;
  model?: string | null;
  createdAt: string;
  updatedAt: string;
  turnCount: number;
  sourceUrl?: string | null;
  recordingPath?: string | null;
  encryptedAtRest: boolean;
  turns: ChatHistoryTurnDto[];
}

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
 * A history read the daemon refused. It is a failed read (TDP-AREQ12), never an
 * empty list: the sidebar keeps the last good list and shows why it is stale.
 */
class HistoryReadRefused extends ApiClientError {
  constructor(
    status: number,
    readonly signInRequired: boolean,
    readonly stepUp: StepUpRequirement | null,
  ) {
    super('The history read was refused', status);
  }
}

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

/** How long the sidebar waits after the last keystroke before it queries. */
const SIDEBAR_QUERY_DEBOUNCE_MS = 200;

/** Decode a percent-encoded route segment once; a malformed encoding is returned unchanged. */
function decodeRouteSegment(segment: string): string {
  try {
    return decodeURIComponent(segment);
  } catch {
    return segment;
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

function ChatConversationHistoryView(props: {
  detail: ChatHistorySessionDetailDto;
  onBackToCoding?: (() => void) | undefined;
}): JSX.Element {
  const accountBadge = () => props.detail.accountEmail || props.detail.profileName || null;

  return (
    <div
      class="flex min-h-0 flex-1 flex-col overflow-hidden bg-surface-page"
      data-testid="chat-conversation-history-view"
    >
      <div class="border-b border-bdr bg-surface-card px-4 py-3">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="min-w-0 flex-1">
            <div class="flex flex-wrap items-center gap-2">
              <span
                class="rounded border border-brand/30 bg-brand/10 px-2 py-0.5 text-[10px] font-semibold uppercase tracking-wider text-brand"
                data-testid="chat-session-provider-badge"
              >
                {props.detail.provider}
              </span>
              <Show when={accountBadge()}>
                <span
                  class="rounded border border-bdr-subtle bg-surface-hover px-2 py-0.5 font-mono text-[11px] text-secondary"
                  data-testid="chat-session-account-badge"
                >
                  {accountBadge()}
                </span>
              </Show>
              <Show when={props.detail.model}>
                <span
                  class="rounded border border-bdr-subtle bg-surface-hover px-2 py-0.5 text-[11px] text-muted"
                  data-testid="chat-session-model-badge"
                >
                  {props.detail.model}
                </span>
              </Show>
              <span class="text-[11px] text-muted">
                {props.detail.turnCount} turn{props.detail.turnCount === 1 ? '' : 's'}
              </span>
            </div>
            <h2
              class="mt-1.5 truncate text-sm font-semibold text-heading"
              data-testid="chat-session-title"
            >
              {props.detail.title}
            </h2>
          </div>
          <div class="flex items-center gap-2">
            <Show when={props.detail.sourceUrl}>
              <a
                href={props.detail.sourceUrl!}
                target="_blank"
                rel="noopener noreferrer"
                class="rounded border border-bdr px-2.5 py-1 text-xs text-secondary transition-colors hover:border-brand/40 hover:text-brand"
                data-testid="chat-session-source-link"
              >
                Open in provider
              </a>
            </Show>
            <Show when={props.onBackToCoding}>
              <button
                type="button"
                onClick={() => props.onBackToCoding?.()}
                class="rounded border border-bdr px-2.5 py-1 text-xs text-secondary transition-colors hover:border-brand/40 hover:text-brand"
                data-testid="chat-session-back-to-coding"
              >
                Back to coding session
              </button>
            </Show>
          </div>
        </div>
      </div>

      <div
        class="min-h-0 flex-1 space-y-3 overflow-y-auto p-4"
        data-testid="chat-conversation-turns-list"
      >
        <For each={props.detail.turns}>
          {turn => (
            <div
              class={`rounded-lg border p-3 ${
                turn.role === 'user'
                  ? 'border-brand/25 bg-brand/5'
                  : 'border-bdr-subtle bg-surface-card'
              }`}
              data-testid="chat-conversation-turn"
              data-turn-role={turn.role}
            >
              <div class="mb-1.5 flex items-center justify-between gap-2 text-[11px] text-muted">
                <span class="font-semibold uppercase tracking-wider text-secondary">
                  {turn.role}
                </span>
                <div class="flex items-center gap-2">
                  <Show when={turn.model}>
                    <span class="font-mono">{turn.model}</span>
                  </Show>
                  <Show when={turn.timestamp}>
                    <span>{turn.timestamp}</span>
                  </Show>
                </div>
              </div>
              <Markdown source={turn.content} testId="chat-conversation-turn-content" />
              <CitationChips citations={turn.citations} />
            </div>
          )}
        </For>
        <Show when={props.detail.turns.length === 0}>
          <div class="py-8 text-center text-xs text-muted">
            No conversation turns recorded for this session.
          </div>
        </Show>
      </div>
    </div>
  );
}

/**
 * A `ref` that keeps `inert` on the element while `hidden()` is true. Views that
 * stay mounted while another is shown (TDP-AREQ4, TDP-AREQ11) are removed from
 * the layout by their `hidden` class and from the tab order and the
 * accessibility tree by `inert`. Set as an attribute, which every browser
 * reflects to the `inert` property, so it also holds where the property is
 * missing.
 */
function hiddenWhen(hidden: () => boolean): (element: HTMLElement) => void {
  return element => createEffect(() => element.toggleAttribute('inert', hidden()));
}

export default function TaskDetailsPage() {
  const params = useParams();
  return (
    <Suspense fallback={<TaskDetailsLoadingState taskId={params['id']} />}>
      {/*
        Keyed on the route's id (TDP-AREQ14): a navigation to another task
        builds a fresh page, so no resource, terminal or timeline of the first
        session can linger through the router's transition
        (`resource.latest` keeps the previous value while the next one loads).
        That lets Prev/Next be a client-side route change instead of a document
        reload. App-level state, such as the sidebar's session list, lives
        outside this key and survives it. (`For` over a one-element array, not a
        keyed `Show`: the keyed `Show` tracks the page's own reads and rebuilds
        it in a loop.)
      */}
      <For each={[params['id']]}>{() => <TaskDetailsPageInner />}</For>
    </Suspense>
  );
}

function TaskDetailsPageInner() {
  const params = useParams();
  const navigate = useNavigate();
  const { setBreadcrumbs } = useBreadcrumbs();
  const { capabilities } = usePlatform();

  // Session-Sharing WS9: the Share control's scope policy is server-driven,
  // sourced from the platform capabilities `sharing` object (mirroring the
  // operator's `sharing.default-scope` / `max-scope`). Falls back to the
  // conservative `org_members` default when capabilities omit it.
  const sharingPolicy = createMemo(() => sharingPolicyFromCapabilities(capabilities().sharing));

  const taskId = createMemo(() => params['id']);
  const [clientMounted, setClientMounted] = createSignal(!isServer);
  const browserTaskId = createMemo(() => (clientMounted() ? taskId() : undefined));
  const [searchQuery, setSearchQuery] = createSignal('');
  const [statusFilter, setStatusFilter] = createSignal<string>('all');
  const [showFeedbackPanel, setShowFeedbackPanel] = createSignal(true);
  const [showSemanticSearch, setShowSemanticSearch] = createSignal(false);
  const [isTaskListVisible, setTaskListVisible] = createSignal(true);
  const [isFilesVisible, setFilesVisible] = createSignal(true);
  const [promptSubmissionState, setPromptSubmissionState] = createSignal<
    'idle' | 'submitting' | 'unconfirmed' | 'confirmed'
  >('idle');
  const [exportingFormat, setExportingFormat] =
    createSignal<ConversationExportDownloadFormat | null>(null);
  const [exportError, setExportError] = createSignal<string | null>(null);
  const [semanticIndexStatus, setSemanticIndexStatus] =
    createSignal<SemanticSearchStatusResponse | null>(null);
  const [selectedSessionId, setSelectedSessionId] = createSignal<string | null>(null);
  const [streamTerminalSessionId, setStreamTerminalSessionId] = createSignal<string | null>(null);
  const [selectedBranchId, setSelectedBranchId] = createSignal<string | null>(null);
  const [pendingBranchPoint, setPendingBranchPoint] = createSignal<{
    position: number;
    momentId: string;
  } | null>(null);
  const [timelineSeek, setTimelineSeek] = createSignal<{
    momentId: string;
    snapshotId: string;
    mountPath: string;
  } | null>(null);
  const [timelineBusyMoment, setTimelineBusyMoment] = createSignal<string | null>(null);
  const [filePreviews, setFilePreviews] = createSignal<Record<string, FilePreviewState>>({});
  // Click-to-open (M6): an unmodified file opened read-only in the sidebar from
  // an activity-text file link. Modified files open via the diff path instead.
  const [openedReadonlyFile, setOpenedReadonlyFile] = createSignal<OpenedReadonlyFile | null>(null);
  const [diffError, setDiffError] = createSignal<string | null>(null);
  const [sessionFilesError, setSessionFilesError] = createSignal<string | null>(null);
  // Session-Analytics M4: recorded-changes browser panel (opened by the
  // "N changes recorded · S MB" chip) and a live footprint override applied
  // after a reclaim so the header chip updates without a refetch.
  const [showSnapshotBrowser, setShowSnapshotBrowser] = createSignal(false);
  const [footprintOverride, setFootprintOverride] = createSignal<SessionSnapshotFootprint | null>(
    null,
  );
  const taskDetailsLayout = createMemo(
    () =>
      new TaskDetailsLayoutVM({
        initialTaskListVisible: isTaskListVisible(),
        initialFilesVisible: isFilesVisible(),
      }),
  );

  // M8 — center-panel view switch (Activity ⇄ Terminal), mirroring the TUI
  // native-TUI ⇄ Activity switch. Switching to Terminal collapses the files
  // sidebar to widen the center column for the agent's fixed grid; the prior
  // files-panel visibility is restored on switch-back. We never resize the
  // shared agent PTY to fit — only the surrounding layout adapts.
  //
  // Which view shows is derived (`center-view-vm`): the Terminal for a session
  // that has one, unless the viewer chose Activity, whose choice is kept per
  // browser. The effect that applies it is below, where `task` is known.
  const [centerViewChoice, setCenterViewChoice] = createSignal<CenterView | null>(
    readCenterViewPreference(),
  );
  // Set when an ended session's recording played back without a byte of
  // terminal output: it has nothing to show in the Terminal view.
  const [recordingHadNoTerminal, setRecordingHadNoTerminal] = createSignal(false);
  const [centerView, setCenterView] = createSignal<CenterView>('activity');
  // TDP-AREQ11: the terminal is created the first time the Terminal view is shown
  // and then kept (hidden, not destroyed) so switching back and forth is a
  // visibility swap and the xterm instance and its socket survive.
  const [terminalOpened, setTerminalOpened] = createSignal(false);
  createEffect(() => {
    if (centerView() === 'terminal') setTerminalOpened(true);
  });
  const [terminalGrid, setTerminalGrid] = createSignal<TerminalGridSize>({ cols: 80, rows: 24 });
  let filesVisibleBeforeTerminal = true;

  // Legible monospace cell metrics used to size the center column to the grid.
  // (Deterministic default; real per-glyph measurement would refine this but is
  // not needed for the layout policy.)
  const TERMINAL_CELL_METRICS: CellMetrics = { cellWidthPx: 8, cellHeightPx: 17 };

  const terminalViewLayout = createMemo(() =>
    computeTerminalViewLayout({
      grid: terminalGrid(),
      metrics: TERMINAL_CELL_METRICS,
      // Conservative available width (both sidebars shown); the real column is
      // flex and widens further once the files sidebar collapses.
      availableWidthPx: 640,
      filesSidebarWidthPx: 384,
    }),
  );

  const applyCenterView = (next: CenterView) => {
    if (next === centerView()) return;
    if (next === 'terminal') {
      filesVisibleBeforeTerminal = isFilesVisible();
      const layout = terminalViewLayout();
      if (layout.collapseFiles) {
        setFilesVisible(false);
      }
      setCenterView('terminal');
    } else {
      setCenterView('activity');
      setFilesVisible(filesVisibleBeforeTerminal);
    }
  };

  // Fetch the task's session DAG so session-scoped actions can target the
  // focused leaf session rather than the logical task id from the route.
  const [taskSessionsSettled, setTaskSessionsSettled] = createSignal(false);
  const [taskSessionsData, { refetch: refetchTaskSessions }] = createResource(
    browserTaskId,
    async id => {
      setTaskSessionsSettled(false);
      if (!id) {
        setTaskSessionsSettled(true);
        return null;
      }
      try {
        return await apiClient.getTaskSessions(id);
      } catch {
        return null;
      } finally {
        setTaskSessionsSettled(true);
      }
    },
    clientOnlyResourceOptions,
  );
  const taskSessionsResolving = createMemo(
    () => !taskSessionsSettled() || taskSessionsData.loading,
  );

  const standaloneSessionGraphSource = createMemo(() => {
    const id = browserTaskId();
    if (!id || taskSessionsResolving()) return undefined;
    const taskSessions = taskSessionsData.latest;
    if ((taskSessions?.sessions?.length ?? 0) > 0) return undefined;
    return id;
  });

  const [standaloneSessionGraphData] = createResource(
    standaloneSessionGraphSource,
    async (id): Promise<TaskSessionsResponse | null> => {
      try {
        const response = await apiClient.listSessions({ perPage: 200 });
        const sessions = buildStandaloneSessionDagFromSessionList({
          routeSessionId: id,
          sessions: response.items,
        });
        if (sessions.length === 0) return null;
        return {
          task_id: id,
          sessions,
          total: sessions.length,
        };
      } catch {
        return null;
      }
    },
    clientOnlyResourceOptions,
  );

  const taskSessionGraph = createMemo(() => {
    const taskSessions = taskSessionsData.latest;
    if ((taskSessions?.sessions?.length ?? 0) > 0) return taskSessions;
    return standaloneSessionGraphData.latest;
  });

  const standaloneSessionId = createMemo(() => {
    const id = browserTaskId();
    if (!id) return undefined;
    if (taskSessionsResolving()) return undefined;
    const taskSessions = taskSessionsData.latest;
    if ((taskSessions?.sessions?.length ?? 0) > 0) return undefined;
    const fallbackSessions = standaloneSessionGraphData.latest;
    if ((fallbackSessions?.sessions?.length ?? 0) > 0) return undefined;
    return id;
  });

  const taskScopedId = createMemo(() =>
    resolveTaskScopedRouteId({
      routeId: taskId(),
      taskSessions: taskSessionsData.latest,
      taskSessionsLoading: taskSessionsResolving(),
    }),
  );

  const [standaloneSessionData] = createResource(
    standaloneSessionId,
    async id => {
      if (!id) return null;
      try {
        return await apiClient.getSession(id);
      } catch {
        return null;
      }
    },
    clientOnlyResourceOptions,
  );

  const focusedSessionId = createMemo(() => {
    const taskSessions = taskSessionGraph();
    if (taskSessionsResolving()) {
      return undefined;
    }

    if (taskSessions?.sessions?.length) {
      const id = taskId();
      return (
        resolveSelectedLeafSessionId({
          taskId: id,
          sessions: taskSessions.sessions,
          selectedSessionId: selectedSessionId(),
        }) ?? undefined
      );
    }

    if (standaloneSessionData.loading) {
      return undefined;
    }

    return standaloneSessionData.latest?.id;
  });

  // Fetch metadata for the resolved leaf session. A standalone session route is
  // only accepted after `/sessions/{id}` confirms the route id is a session.
  const [taskData] = createResource(
    focusedSessionId,
    async id => {
      if (!id) return null;
      const standaloneSession = standaloneSessionData.latest;
      if (standaloneSession?.id === id) return standaloneSession;

      try {
        return await apiClient.getSession(id);
      } catch (error) {
        console.error('Failed to load task details:', error);
        return null;
      }
    },
    clientOnlyResourceOptions,
  );
  const task = () => taskData.latest ?? standaloneSessionData.latest;

  // M8 — terminal panel is read-only (observer) for finished/recorded sessions
  // (replay), interactive for live sessions. Defined here so it can read the
  // resolved `task`/`focusedSessionId` without a temporal-dead-zone hazard.
  // The viewer's own choice to watch a live session's terminal without typing
  // (the WebSocket's `mode=observer`, enforced by the server and, for a fleet
  // session, by the daemon and the server it runs on; Self-Hosted-Fleet M15).
  const [terminalWatchOnly, setTerminalWatchOnly] = createSignal(false);
  const terminalEnded = createMemo(() => {
    const status = String(
      (task() as { status?: unknown } | null | undefined)?.status ?? '',
    ).toLowerCase();
    return [
      'completed',
      'failed',
      'cancelled',
      'canceled',
      'stopped',
      // A session whose work ended has no live agent, so its terminal must be
      // read-only: opening an interactive socket to it addresses a process
      // that is gone.
      'finished',
      'reclaimed',
    ].includes(status);
  });
  const terminalReadOnly = createMemo(() => terminalEnded() || terminalWatchOnly());

  // The view the page shows (see `center-view-vm`), applied with its sidebar
  // transition whenever an input changes: the session, the viewer's choice,
  // or a recording that turned out to hold no terminal.
  createEffect(
    on(
      () => focusedSessionId(),
      () => setRecordingHadNoTerminal(false),
    ),
  );
  createEffect(() => {
    const hasTerminal = sessionHasTerminal(task());
    const next = centerViewFor({
      hasTerminal: hasTerminal === undefined ? undefined : hasTerminal && !recordingHadNoTerminal(),
      preference: centerViewChoice(),
    });
    // The transition reads layout state it must not subscribe to.
    if (next) untrack(() => applyCenterView(next));
  });
  /** A tab click: the viewer's choice, remembered for every session page. */
  const switchCenterView = (next: CenterView) => {
    setCenterViewChoice(next);
    writeCenterViewPreference(next);
  };
  const terminalWsUrl = createMemo(() => {
    // Only build the WS URL when the Terminal view is active — avoids opening a
    // socket for sessions the user never inspects, and keeps the memo inert
    // (and independent of the rest-client method) until then.
    if (!terminalOpened()) return '';
    const sessionId = focusedSessionId();
    if (!sessionId) return '';
    const build = apiClient.getSessionTerminalWsUrl?.bind(apiClient);
    return build ? build(sessionId, { observer: terminalReadOnly() }) : '';
  });

  const focusedSessionStatus = createMemo<SessionStatus | undefined>(() => {
    const sessionId = focusedSessionId();
    if (!sessionId) return undefined;

    const detailedSession = task();
    if (detailedSession?.id === sessionId) return detailedSession.status;
    return toSessionStatus(
      taskSessionGraph()?.sessions.find(session => session.id === sessionId)?.status,
    );
  });
  const focusedSessionIsTerminal = createMemo(() => {
    const sessionId = focusedSessionId();
    return (
      sessionId != null &&
      (streamTerminalSessionId() === sessionId || isTerminalStatus(focusedSessionStatus() ?? ''))
    );
  });
  // An ended session has no live terminal: the WebSocket answers 409
  // `no_live_execution` ("use the recording replay endpoints", API.md § "Attach
  // Session Terminal"). Its `/pty` stream replays the recorded terminal and
  // ends, so that is what the panel plays back instead.
  const terminalRecordingUrl = createMemo(() => {
    if (!terminalOpened()) return '';
    const sessionId = focusedSessionId();
    if (!sessionId || !focusedSessionIsTerminal()) return '';
    return sessionPtyUrlFromEventsUrl(apiClient.getSessionEventsUrl(sessionId));
  });

  // Do not create any live-session consumer until REST has resolved status.
  // This prevents a terminal page from briefly opening an EventSource that the
  // browser would then retry before the completed status reaches the view.
  const liveFocusedSessionId = createMemo(() => {
    const sessionId = focusedSessionId();
    const status = focusedSessionStatus();
    if (!sessionId || !status || focusedSessionIsTerminal()) return undefined;
    return sessionId;
  });
  // FM4: accumulate the executor-emitted `source=terminal` link spans for the
  // focused session so the xterm.js TerminalPanel can overlay clickable file
  // paths. We tap the SAME multiplexed `/events` subscription the activity
  // timeline uses (`subscribeToSession`), filtering for terminal-source
  // `link_spans` events — the panel does no path detection of its own. The
  // subscription lives at the route (not inside TerminalPanel) so spans keep
  // arriving while the user is on the Activity view and are ready when they
  // switch to Terminal.
  const [terminalLinkSpans, setTerminalLinkSpans] = createSignal<LinkSpan[]>([]);
  createEffect(() => {
    if (isServer) return;
    const sessionId = liveFocusedSessionId();
    setTerminalLinkSpans([]);
    if (!sessionId) return;
    const unsubscribe = subscribeToSession(sessionId, event => {
      if (!isLinkSpansEvent(event) || event.source !== SPAN_TERMINAL) return;
      const spans = normalizeLinkSpans(event.spans);
      if (spans.length === 0) return;
      setTerminalLinkSpans(prev => [...prev, ...spans]);
    });
    onCleanup(unsubscribe);
  });

  const taskDetailsResolving = createMemo(() =>
    isTaskDetailsRouteResolving({
      hasResolvedTask: task() != null,
      clientMounted: clientMounted(),
      taskSessionsLoading: taskSessionsResolving(),
      standaloneSessionId: standaloneSessionId(),
      standaloneSessionLoading: standaloneSessionData.loading,
      standaloneSessionSettled: standaloneSessionData.latest !== undefined,
      focusedSessionId: focusedSessionId(),
      focusedSessionLoading: taskData.loading,
      focusedSessionSettled: taskData.latest !== undefined,
    }),
  );

  let lastFocusedSessionId: string | undefined;
  createEffect(() => {
    const sessionId = focusedSessionId();
    if (sessionId !== lastFocusedSessionId) {
      lastFocusedSessionId = sessionId;
      setStreamTerminalSessionId(null);
      setSelectedBranchId(null);
      setPendingBranchPoint(null);
      setTimelineSeek(null);
      setTimelineBusyMoment(null);
    }
  });

  const sessionOptions = createMemo(() => taskSessionGraph()?.sessions ?? []);

  onMount(() => {
    setClientMounted(true);
  });

  const [branchData] = createResource(
    focusedSessionId,
    async sessionId => {
      if (!sessionId) return null;
      try {
        return await apiClient.listAgentHarborFsBranches({ sessionId });
      } catch {
        return null;
      }
    },
    clientOnlyResourceOptions,
  );

  const branchOptions = createMemo<AgentHarborFsBranchInfo[]>(
    () => branchData.latest?.branches ?? [],
  );

  const [sessionTimelineData, { refetch: refetchSessionTimeline }] = createResource(
    focusedSessionId,
    async sessionId => {
      if (!sessionId) return null;
      try {
        return await apiClient.getSessionTimeline(sessionId);
      } catch {
        return null;
      }
    },
    clientOnlyResourceOptions,
  );

  // Session-Analytics M4: the session's recorded changes (filesystem snapshots)
  // + footprint, backing the header "N changes recorded · S MB" chip and the
  // Snapshot Browser reclamation surface.
  const [sessionFsSnapshotsData, { refetch: refetchSessionFsSnapshots }] = createResource(
    focusedSessionId,
    async sessionId => {
      if (!sessionId) return null;
      try {
        return await apiClient.listSessionFsSnapshots(sessionId);
      } catch {
        return null;
      }
    },
    clientOnlyResourceOptions,
  );

  const scrubberTimeline = createMemo<ScrubberTimeline | null>(() => {
    const timeline: SessionTimelineResponse | null | undefined = sessionTimelineData.latest;
    // A timeline without moments (a session with none recorded yet, or a
    // server that answered without the field) has nothing to scrub.
    if (!timeline?.moments?.length) return null;
    const currentMomentId =
      timelineSeek()?.momentId ?? timeline.moments[timeline.moments.length - 1]?.id ?? '';
    return {
      moments: timeline.moments.map(moment => ({
        id: moment.id,
        sessionId: timeline.sessionId,
        label: moment.label,
        timestamp: new Date(Math.max(0, moment.ts) * 1000).toISOString(),
        ...((moment.fsSnapshotId ?? moment.snapshotId)
          ? { snapshotId: moment.fsSnapshotId ?? moment.snapshotId }
          : {}),
        isBranchPoint: Boolean(moment.fsSnapshotId ?? moment.snapshotId),
      })),
      currentMomentId,
      totalDuration: timeline.durationSec,
    };
  });

  // Fetch milestone progress from the REST API
  const [milestoneData] = createResource(
    taskScopedId,
    async id => {
      if (!id) return null;
      try {
        return await apiClient.getTaskMilestones(id);
      } catch {
        return null;
      }
    },
    clientOnlyResourceOptions,
  );

  const milestoneProgress = createMemo(() => new MilestoneProgressVM(milestoneData.latest ?? null));

  // Fetch pending feedback from the REST API
  const [feedbackData, { refetch: refetchFeedback }] = createResource(
    taskScopedId,
    async id => {
      if (!id) return null;
      try {
        return await apiClient.listFeedback(id, { status: 'pending' });
      } catch {
        return null;
      }
    },
    clientOnlyResourceOptions,
  );

  const taskListProgress = createMemo(() => {
    const files = milestoneProgress().files;
    const summaries = files
      .map(file => file.summary)
      .filter(summary => summary.totalMilestones > 0);
    const total = summaries.reduce((sum, summary) => sum + summary.totalMilestones, 0);
    if (total === 0) return null;
    const completed = summaries.reduce((sum, summary) => sum + summary.completedMilestones, 0);
    return {
      percent: Math.round((completed / total) * 100),
      label: `${completed}/${total}`,
    };
  });

  // The sidebar's history query (filter language of
  // specs/Encrypted-Chat-History-Database.md, "Filter language and advanced
  // search in the history sidebar"). It is mirrored in the URL as `?q=`, so a
  // filtered view survives a reload and can be bookmarked; the default (no
  // query) lists every session, coding and chat.
  const [searchParams, setSearchParams] = useSearchParams();
  // `?at=<ms>`: the LLM traffic page's "Show in session timeline" moment,
  // which the activity timeline focuses (specs/LLM-Traffic-Visualizer.md).
  const timelineFocusMoment = () => {
    const at = searchParams['at'];
    const moment = typeof at === 'string' ? Number(at) : NaN;
    return Number.isFinite(moment) && moment > 0 ? moment : undefined;
  };
  const urlHistoryQuery = () => {
    const q = searchParams['q'];
    return typeof q === 'string' ? q : '';
  };
  const [sidebarSearchQuery, setSidebarSearchQuery] = createSignal(urlHistoryQuery());
  // What the list and the URL follow: the query once typing pauses.
  const [settledSidebarQuery, setSettledSidebarQuery] = createSignal(sidebarSearchQuery());
  createEffect(() => {
    const query = sidebarSearchQuery();
    const timer = setTimeout(() => setSettledSidebarQuery(query), SIDEBAR_QUERY_DEBOUNCE_MS);
    onCleanup(() => clearTimeout(timer));
  });
  createEffect(() => {
    const query = settledSidebarQuery();
    if (!clientMounted() || query === urlHistoryQuery()) return;
    setSearchParams({ q: query === '' ? undefined : query }, { replace: true });
  });
  // Back/forward or an edited address changes `?q=` from outside. Our own
  // write is reported back with the settled value itself, so it is ignored.
  createEffect(
    on(urlHistoryQuery, query => {
      if (query === settledSidebarQuery()) return;
      setSidebarSearchQuery(query);
      setSettledSidebarQuery(query);
    }),
  );
  const parsedSidebarQuery = createMemo(() => parseHistoryQuery(settledSidebarQuery()));
  /** A sidebar route that keeps the current history query. */
  const withSidebarQuery = (path: string) => {
    const query = settledSidebarQuery();
    return query === '' ? path : `${path}?${new URLSearchParams({ q: query }).toString()}`;
  };

  const [historyFacets, setHistoryFacets] = createSignal<HistoryFacets>(emptyHistoryFacets());
  // The sidebar's list lives in the app-wide store (TDP-AREQ12, TDP-AREQ14): a
  // refused or failed read leaves the last good list in place.
  const unifiedSidebarSessions = () => sidebarSessionList.state().items;
  const sidebarListStale = createMemo(() => {
    const status = sidebarSessionList.state().status;
    return status.kind === 'stale' ? status : null;
  });
  // SDS5: the daemon refused the history because this WebUI has not signed in.
  const historySignInRequired = () => {
    const error = sidebarListStale()?.error;
    return error instanceof HistoryReadRefused && error.signInRequired;
  };
  // SDS6: the daemon asked for a step-up before serving more history. After a
  // granted step-up the generation moves on, so the history reads again.
  const [historyStepUp, setHistoryStepUp] = createSignal<StepUpRequirement | null>(null);
  const [historyReadGeneration, setHistoryReadGeneration] = createSignal(0);
  const [selectedChatSessionId, setSelectedChatSessionId] = createSignal<string | null>(null);
  const [activeChatSession, setActiveChatSession] =
    createSignal<ChatHistorySessionDetailDto | null>(null);

  // Facets feed completion and the advanced-search panel; they carry no
  // content. Refreshed whenever the listed sessions change, so a newly
  // synced account becomes completable without a reload.
  createEffect(
    on(unifiedSidebarSessions, () => {
      if (!clientMounted()) return;
      let cancelled = false;
      void fetchChatHistoryFacets().then(facets => {
        if (!cancelled) setHistoryFacets(facets);
      });
      onCleanup(() => {
        cancelled = true;
      });
    }),
  );

  // Fetch unified coding + chat sessions for the left sidebar when the settled query changes.
  // Invalid terms are not sent (the parser excludes them), so a typo narrows nothing.
  createEffect(() => {
    if (!clientMounted()) return;
    const params = historyQueryToRestParams(parsedSidebarQuery(), { limit: 100 });
    historyReadGeneration();
    let cancelled = false;
    void sidebarSessionList.refresh(params).then(() => {
      if (cancelled) return;
      const error = sidebarListStale()?.error;
      if (error instanceof HistoryReadRefused && error.stepUp) setHistoryStepUp(error.stepUp);
    });
    onCleanup(() => {
      cancelled = true;
    });
  });

  // Fetch decrypted chat session details when a chat session is selected in the sidebar
  // or when the route id resolves to a chat session.
  createEffect(() => {
    if (!clientMounted()) return;
    const explicitChatId = selectedChatSessionId();
    // The router hands us the path segment still percent-encoded, so a chat id
    // such as `gemini%3Aalice%40example.com%3A…` (the form deep links produce)
    // must be decoded once before it is re-encoded for the API call.
    const routeId =
      !explicitChatId && task() == null && !taskDetailsResolving() ? browserTaskId() : undefined;
    const fallbackRouteId = routeId === undefined ? undefined : decodeRouteSegment(routeId);
    const targetId = explicitChatId ?? fallbackRouteId;
    if (!targetId) {
      setActiveChatSession(null);
      return;
    }
    historyReadGeneration();
    let cancelled = false;
    void fetchChatHistorySessionDetail(targetId).then(({ detail, stepUp }) => {
      if (!cancelled) {
        if (stepUp) setHistoryStepUp(stepUp);
        if (detail && (detail.sessionKind === 'chat' || explicitChatId != null)) {
          setActiveChatSession(detail);
        } else {
          setActiveChatSession(null);
        }
      }
    });
    onCleanup(() => {
      cancelled = true;
    });
  });

  const taskHistoryItems = createMemo((): TaskListItemProps[] => {
    const progress = taskListProgress();
    const focused = focusedSessionId();
    const sessions = sessionOptions();
    const chatActive = selectedChatSessionId() != null;

    if (sessions.length > 0) {
      return sessions.map((session, index) => {
        const item: TaskListItemProps = {
          sessionId: session.id,
          prompt: taskSessionDisplayTitle(session, index),
          status: toTaskHistoryStatus(session.status),
          isSelected: !chatActive && session.id === focused,
          onClick: id => {
            setSelectedChatSessionId(null);
            setSelectedSessionId(id || null);
          },
        };
        const agentName = formatAgentLabel(taskSessionAgent(session));
        if (agentName) {
          item.agentName = agentName;
        }
        if (session.id === focused && progress) {
          item.progressPercent = progress.percent;
          item.progressLabel = progress.label;
        }
        return item;
      });
    }

    const currentTask = task();
    const currentTaskId = taskId();
    if (!currentTask || !currentTaskId) return [];
    const item: TaskListItemProps = {
      sessionId: currentTaskId,
      prompt: promptDisplayTitle(currentTask.prompt, `Task ${currentTaskId}`),
      status: toTaskHistoryStatus(currentTask.status),
      isSelected: !chatActive,
      onClick: id => {
        setSelectedChatSessionId(null);
        setSelectedSessionId(id || null);
      },
    };
    const agentName = formatSessionAgentLabel(currentTask.agent);
    if (agentName) {
      item.agentName = agentName;
    }
    if (progress) {
      item.progressPercent = progress.percent;
      item.progressLabel = progress.label;
    }
    return [item];
  });

  // The provider (coding agent) of each of the current task's own sessions,
  // for matching `provider:` filters against sessions the sidebar lists
  // without the server.
  const localSessionProviders = createMemo(() => {
    const providers = new Map<string, string>();
    sessionOptions().forEach(session => {
      const agent = sessionAgentProvider(taskSessionAgent(session));
      if (agent) providers.set(session.id, agent);
    });
    const currentTaskId = taskId();
    const agent = sessionAgentProvider(task()?.agent);
    if (currentTaskId && agent && !providers.has(currentTaskId)) {
      providers.set(currentTaskId, agent);
    }
    return providers;
  });

  const filteredCodingTaskHistoryItems = createMemo((): TaskListItemProps[] => {
    const query = parsedSidebarQuery();
    const providers = localSessionProviders();
    const baseItems = taskHistoryItems();
    const filteredBase = baseItems.filter(item =>
      historyQueryAdmitsLocalCodingSession(query, {
        provider: providers.get(item.sessionId),
        searchTexts: [item.prompt, item.sessionId, item.agentName ?? ''],
      }),
    );

    // A session the server matched but the local check could not (it has no
    // timestamps locally, say) still shows, from the server's result.
    const existingIds = new Set(filteredBase.map(item => item.sessionId));
    const indexedCoding = unifiedSidebarSessions()
      .filter(item => item.sessionKind === 'coding' && !existingIds.has(item.id))
      .map(
        (item): TaskListItemProps => ({
          sessionId: item.id,
          prompt: item.title || item.id,
          status: 'completed',
          isSelected:
            selectedChatSessionId() == null &&
            (focusedSessionId() === item.id || taskId() === item.id),
          ...(item.provider ? { agentName: item.provider } : {}),
          onClick: id => {
            setSelectedChatSessionId(null);
            navigate(withSidebarQuery(`/tasks/${encodeURIComponent(id)}`));
          },
        }),
      );

    return [...filteredBase, ...indexedCoding];
  });

  const sidebarChatHistoryItems = createMemo((): ChatHistorySessionItemDto[] => {
    const chats = unifiedSidebarSessions().filter(item => item.sessionKind === 'chat');
    // Browse newest conversation first by its real last activity; a keyword
    // search keeps the server's relevance order (filters alone do not rank).
    return parsedSidebarQuery().freeText.trim().length > 0 ? chats : sortByLastActivity(chats);
  });

  const diffTarget = createMemo(() => {
    const branchId = selectedBranchId();
    if (branchId) return `branch:${branchId}`;
    return undefined;
  });

  // Fetch snapshot-backed diff data from the selected session or branch.
  const [diffData] = createResource(
    diffTarget,
    async (target): Promise<SnapshotBackedDiffResponse | null> => {
      setDiffError(null);
      try {
        const separator = target.indexOf(':');
        if (separator < 0) return null;
        const kind = target.slice(0, separator);
        const id = target.slice(separator + 1);
        if (!id) return null;

        if (kind === 'branch') {
          return await apiClient.diffAgentHarborFsBranch(id);
        }
        return null;
      } catch (error) {
        setDiffError(describeApiError(error, 'Failed to inspect session diff'));
        return null;
      }
    },
    clientOnlyResourceOptions,
  );

  const sessionFileBrowsingTarget = createMemo(() => {
    if (selectedBranchId()) return undefined;
    const sessionId = focusedSessionId();
    if (!sessionId) return undefined;
    return {
      sessionId,
      snapshotId: timelineSeek()?.snapshotId,
    };
  });

  const [sessionFilesData] = createResource(
    sessionFileBrowsingTarget,
    async target => {
      if (!target) return null;
      setSessionFilesError(null);
      try {
        return await apiClient.listSessionFiles(target.sessionId, {
          page: 1,
          perPage: 100,
          ...(target.snapshotId ? { snapshotId: target.snapshotId } : {}),
        });
      } catch (error) {
        setSessionFilesError(describeApiError(error, 'Failed to inspect session files'));
        return null;
      }
    },
    clientOnlyResourceOptions,
  );

  const sessionFileBrowsingAvailable = createMemo(
    () =>
      !selectedBranchId() &&
      sessionFilesData.latest !== null &&
      sessionFilesData.latest !== undefined,
  );

  // Derive workspace path from selected session metadata.
  const workspacePath = createMemo(() => task()?.workspace?.mountPath ?? '');
  const workspaceName = createMemo(() =>
    getRepoName(task()?.vcs?.repo_url, task()?.workspace?.mountPath),
  );
  const startingPointSummary = createMemo(() => buildTaskDetailsStartingPointSummary(task()));
  // A session restored by prompt replay (`contextReconstruction: "replay"`,
  // specs/Agent-Time-Travel.md) is marked with the server's warning.
  const contextReconstructionHint = createMemo(() =>
    buildTaskDetailsContextReconstructionHint(task()),
  );
  const [branchMaintenanceStatusData] = createResource(browserTaskId, async id => {
    if (!id) return null;
    try {
      return await apiClient.getStartingPointBranchMaintenanceStatus();
    } catch {
      return null;
    }
  });
  const startingPointMaintenanceStatus = createMemo(() =>
    buildTaskDetailsStartingPointMaintenanceStatus({
      session: task(),
      status: branchMaintenanceStatusData(),
    }),
  );
  const [startingPointImageGcStatusData] = createResource(browserTaskId, async id => {
    if (!id) return null;
    try {
      return await apiClient.getStartingPointImageGcStatus();
    } catch {
      return null;
    }
  });
  const startingPointImageGcStatus = createMemo(() =>
    buildTaskDetailsStartingPointImageGcStatus(startingPointImageGcStatusData()),
  );

  // Fetch semantic index status when workspace path is available
  createEffect(() => {
    const wp = workspacePath();
    if (!wp) return;
    apiClient
      .getSemanticSearchStatus(wp)
      .then(s => setSemanticIndexStatus(s))
      .catch(() => setSemanticIndexStatus(null));
  });

  /**
   * Parse a unified diff string into a map of file path -> diff content.
   * Splits on `diff --git a/` boundaries and extracts the file path from
   * each chunk header.
   */
  const parsedDiffs = createMemo((): Map<string, string> => {
    if (sessionFileBrowsingAvailable()) return new Map();
    const data = diffData.latest;
    if (!data?.diff) return new Map();

    const chunks = data.diff.split(/^diff --git a\//m).filter(Boolean);
    const result = new Map<string, string>();

    for (const chunk of chunks) {
      // First line has: <path> b/<path>\n
      const firstNewline = chunk.indexOf('\n');
      if (firstNewline < 0) continue;
      const header = chunk.slice(0, firstNewline);
      // Extract file paths from "oldPath b/newPath" pattern.
      const spaceB = header.indexOf(' b/');
      const oldPath = spaceB >= 0 ? header.slice(0, spaceB) : header.trim();
      const filePath = spaceB >= 0 ? header.slice(spaceB + 3).trim() : oldPath;
      if (!filePath) continue;

      // Prefer the hunk body for text files, but keep metadata-only content for
      // binary files and pure renames where no hunk exists.
      const body = chunk.slice(firstNewline + 1);
      const hunkStart = chunk.indexOf('@@');
      const content = hunkStart >= 0 ? chunk.slice(hunkStart) : body;
      result.set(filePath, content);
      if (oldPath && oldPath !== filePath) {
        result.set(oldPath, content);
      }
    }

    return result;
  });

  /**
   * Parse the stat field to build a list of modified files.
   * Stat lines look like: " src/foo.rs | 5 +++--"
   */
  const diffModifiedFiles = createMemo((): ModifiedFile[] | null => {
    if (sessionFileBrowsingAvailable()) {
      return (sessionFilesData.latest?.items ?? []).map((file: SessionFileMetadata) => {
        const modifiedFile: ModifiedFile = {
          path: file.path,
          status: file.status,
          linesAdded: file.linesAdded,
          linesRemoved: file.linesRemoved,
          binary: file.binary,
        };
        if (file.oldPath !== undefined) {
          modifiedFile.oldPath = file.oldPath;
        }
        return modifiedFile;
      });
    }

    const data = diffData.latest;
    if (!data) return null;

    if (data.files?.length) {
      return data.files.map((file: SnapshotDiffFileStat) => {
        const modifiedFile: ModifiedFile = {
          path: file.path,
          status: file.status,
          linesAdded: file.linesAdded,
          linesRemoved: file.linesRemoved,
          binary: file.binary,
        };
        if (file.oldPath !== undefined) {
          modifiedFile.oldPath = file.oldPath;
        }
        return modifiedFile;
      });
    }

    if (!data.stat) return null;

    const files: ModifiedFile[] = [];
    const lines = data.stat.split('\n');

    for (const line of lines) {
      const match = line.match(/^\s*(.+?)\s+\|\s+(\d+)\s+(\+*)(-*)\s*$/);
      if (!match) continue;

      const path = match[1]!.trim();
      const plusCount = match[3]?.length ?? 0;
      const minusCount = match[4]?.length ?? 0;

      let status = 'modified';
      if (minusCount === 0 && plusCount > 0) status = 'added';
      if (plusCount === 0 && minusCount > 0) status = 'deleted';

      files.push({ path, status, linesAdded: plusCount, linesRemoved: minusCount });
    }

    return files.length > 0 ? files : null;
  });

  const sessionFilesDiffSummary = createMemo((): DiffSummaryStats | null => {
    if (!sessionFileBrowsingAvailable()) return null;
    const files = diffModifiedFiles() ?? [];
    const linesAdded = files.reduce((sum, file) => sum + file.linesAdded, 0);
    const linesRemoved = files.reduce((sum, file) => sum + file.linesRemoved, 0);
    return {
      filesChanged: files.length,
      linesAdded,
      linesRemoved,
      stat: '',
    };
  });

  const sessionFilesComparisonNote = createMemo((): string | undefined => {
    if (!sessionFileBrowsingAvailable()) return undefined;
    const response = sessionFilesData.latest as
      | { baseSnapshot?: unknown; snapshot?: unknown; items?: unknown[] }
      | null
      | undefined;
    if (!response?.items?.length) return undefined;

    const base = response.baseSnapshot as Record<string, unknown> | undefined;
    const snapshot = response.snapshot as Record<string, unknown> | undefined;
    if (base?.['kind'] === 'git' && base?.['id'] === 'HEAD' && snapshot?.['kind'] === 'git') {
      const target = typeof snapshot['id'] === 'string' ? snapshot['id'] : 'the current worktree';
      return `Compared with HEAD and ${target}; dirty in-place sessions can include changes that existed before this session.`;
    }

    return undefined;
  });

  const displayedDiffSummary = createMemo((): DiffSummaryStats | null => {
    const sessionSummary = sessionFilesDiffSummary();
    if (sessionSummary) return sessionSummary;
    return (diffData.latest as DiffSummaryStats | null | undefined) ?? null;
  });

  const matchesFileFilters = (file: ModifiedFile): boolean => {
    const query = searchQuery().toLowerCase();
    const status = statusFilter();
    const matchesSearch = query === '' || file.path.toLowerCase().includes(query);
    const matchesStatus = status === 'all' || file.status === status;
    return matchesSearch && matchesStatus;
  };

  const sessionFileDiffCacheScope = createMemo(() => {
    if (!sessionFileBrowsingAvailable()) return undefined;
    const sessionId = focusedSessionId();
    if (!sessionId) return undefined;
    return `${sessionId}\u0000${timelineSeek()?.snapshotId ?? ''}`;
  });

  const [sessionFileDiffs, setSessionFileDiffs] = createSignal<
    Record<string, SessionFileDiffState>
  >({});
  let activeSessionFileDiffScope: string | undefined;
  createEffect(() => {
    const scope = sessionFileDiffCacheScope();
    if (scope === activeSessionFileDiffScope) return;
    activeSessionFileDiffScope = scope;
    setSessionFileDiffs({});
  });

  const requestSessionFileDiff = (file: ModifiedFile) => {
    const scope = sessionFileDiffCacheScope();
    const sessionId = focusedSessionId();
    if (!scope || !sessionId || selectedBranchId()) return;

    const path = file.path;
    const existing = sessionFileDiffs()[path];
    if (existing?.loading || existing?.diff !== undefined) return;

    setSessionFileDiffs(current => ({
      ...current,
      [path]: { ...current[path], loading: true, error: undefined },
    }));

    const snapshotId = timelineSeek()?.snapshotId;
    void apiClient
      .diffSessionFile(sessionId, path, snapshotId ? { snapshotId } : undefined)
      .then(response => {
        if (sessionFileDiffCacheScope() !== scope) return;
        setSessionFileDiffs(current => ({
          ...current,
          [path]: { diff: response.diff, loading: false },
        }));
      })
      .catch(error => {
        if (sessionFileDiffCacheScope() !== scope) return;
        setSessionFileDiffs(current => ({
          ...current,
          [path]: {
            ...current[path],
            loading: false,
            error: describeApiError(error, 'Failed to load diff'),
          },
        }));
      });
  };

  createEffect(() => {
    if (!sessionFileBrowsingAvailable()) {
      setSessionFileDiffs({});
    }
  });

  /**
   * Get diff content for a file path from the parsed API diff data.
   * Returns an empty string when no diff is available for the file.
   */
  const getDiffForFile = (filePath: string): string => {
    return sessionFileDiffs()[filePath]?.diff ?? parsedDiffs().get(filePath) ?? '';
  };

  const getDiffStateForFile = (filePath: string): SessionFileDiffState | undefined => {
    return sessionFileDiffs()[filePath];
  };

  const pendingFeedbackItems = createMemo((): FeedbackResponseItem[] => {
    const data = feedbackData.latest;
    if (!data) return [];
    return data.items.filter(item => item.status === 'pending');
  });

  const pendingFeedbackCount = createMemo(() => pendingFeedbackItems().length);

  const recentSessionEvents = createMemo((): SessionEvent[] => {
    const currentTask = task();
    if (!currentTask || currentTask.id !== focusedSessionId()) return [];
    const events = currentTask.recent_events ?? [];
    return events.filter((event): event is SessionEvent => {
      return (
        typeof event === 'object' &&
        event !== null &&
        typeof (event as { type?: unknown }).type === 'string'
      );
    });
  });

  const initialActivityEvents = createMemo((): SessionEvent[] => {
    const events: SessionEvent[] = [];
    const seen = new Set<string>();
    const focusedId = focusedSessionId();
    const timelineEvents =
      sessionTimelineData.latest?.sessionId === focusedId
        ? timelineMomentsToSessionEvents(sessionTimelineData.latest)
        : [];
    for (const event of [...timelineEvents, ...recentSessionEvents()]) {
      const key = JSON.stringify(event);
      if (seen.has(key)) continue;
      seen.add(key);
      events.push(event);
    }
    return events;
  });

  // Bind the event array to the resource that produced it. `link_spans` and
  // several durable timeline projections intentionally omit a session ID, so
  // the consumer cannot safely infer ownership from event contents alone when
  // focus changes before the replacement resource value arrives.
  const initialActivityEventsOwnerSessionId = createMemo((): string | undefined => {
    const focusedId = focusedSessionId();
    if (!focusedId) return undefined;
    const timelineOwnsBatch = sessionTimelineData.latest?.sessionId === focusedId;
    const taskOwnsBatch = task()?.id === focusedId;
    return timelineOwnsBatch || taskOwnsBatch ? focusedId : undefined;
  });

  // Session-Analytics M4: derive the Task Details header health chips.
  //
  // - changes-recorded + disk footprint come from the fs-snapshots endpoint
  //   (a live footprint override, set after a reclaim, takes precedence);
  // - halts-prevented is derived from the session event stream, mirroring the
  //   analytics metric (`crates/ah-analytics/src/prevented_halts.rs`).
  const recordedChanges = createMemo<SessionFsSnapshot[]>(
    () => sessionFsSnapshotsData.latest?.snapshots ?? [],
  );

  const sessionFootprint = createMemo<SessionSnapshotFootprint | null>(
    () => footprintOverride() ?? sessionFsSnapshotsData.latest?.footprint ?? null,
  );

  const preventedHaltsCount = createMemo(() =>
    countPreventedHaltEvents(initialActivityEvents() as unknown as PreventedHaltSourceEvent[]),
  );

  const healthChips = createMemo(() => {
    const sessionId = focusedSessionId();
    if (!sessionId) return null;
    const footprint = sessionFootprint();
    return deriveTaskHealthChips({
      sessionId,
      preventedHalts: preventedHaltsCount(),
      changesRecorded: footprint?.snapshotCount ?? recordedChanges().length,
      diskBytes: footprint?.totalNominalBytes ?? 0,
    });
  });

  // Reset the post-reclaim footprint override + close the browser when the
  // focused session changes so stale state never leaks across sessions.
  createEffect(() => {
    focusedSessionId();
    setFootprintOverride(null);
    setShowSnapshotBrowser(false);
  });

  const handleHealthChipActivate = (intent: HealthChipNavIntent) => {
    if (intent.target === 'snapshot-browser') {
      setShowSnapshotBrowser(true);
      return;
    }
    // analytics-session deep-link seam — the destination Analytics screen lands
    // in SA M5; navigating to the route is the stable M4 navigation seam.
    navigate(intent.route);
  };

  const handleReclaimSnapshots = async (snapshotIds: string[]) => {
    const sessionId = focusedSessionId();
    if (!sessionId) {
      throw new Error('No focused session for reclaim');
    }
    return apiClient.reclaimSessionFsSnapshots(sessionId, { snapshotIds });
  };

  const handleFeedbackRespond = async (feedbackId: string, response: unknown) => {
    const id = taskScopedId();
    if (!id) return;
    try {
      await apiClient.respondToFeedback(id, feedbackId, { response });
      refetchFeedback();
    } catch (error) {
      console.error('Failed to respond to feedback:', error);
    }
  };

  const handleSubmitPrompt = async (text: string) => {
    const sessionId = focusedSessionId();
    if (!sessionId) return;

    setPromptSubmissionState('submitting');
    try {
      const branchPoint = pendingBranchPoint();
      if (branchPoint) {
        const response = await apiClient.branchSessionFromMoment(sessionId, {
          momentId: branchPoint.momentId,
          name: `branch-${branchPoint.position}`,
          injectedMessage: text,
        });
        setSelectedSessionId(response.id);
        setSelectedBranchId(response.branchId);
        setPendingBranchPoint(null);
        refetchTaskSessions();
        refetchSessionTimeline();
        setPromptSubmissionState('confirmed');
        window.setTimeout(() => setPromptSubmissionState('idle'), 1200);
        return;
      }

      const response = await apiClient.promptSession(sessionId, text);
      setPromptSubmissionState(response.accepted ? 'confirmed' : 'idle');
      window.setTimeout(() => setPromptSubmissionState('idle'), 1200);
    } catch (error) {
      console.error('Failed to submit prompt:', error);
      setPromptSubmissionState('idle');
    }
  };

  const handleTimelineBranch = (position: number, momentId?: string) => {
    const sessionMomentId = toSessionMomentId(momentId);
    if (!sessionMomentId) return;
    setPendingBranchPoint({ position, momentId: sessionMomentId });
    setSelectedBranchId(null);
  };

  const handleScrubberMomentClick = async (momentId: string) => {
    const sessionId = focusedSessionId();
    if (!sessionId || timelineBusyMoment()) return;
    setTimelineBusyMoment(momentId);
    try {
      const response = await apiClient.seekSession(sessionId, {
        momentId,
        pausePlayer: true,
        mountReadonly: true,
      });
      setTimelineSeek({
        momentId,
        snapshotId: response.snapshotId,
        mountPath: response.mountPath,
      });
      setSelectedBranchId(null);
      setFilePreviews({});
    } catch (error) {
      console.error('Failed to seek session timeline:', error);
    } finally {
      setTimelineBusyMoment(null);
    }
  };

  const handleScrubberBranch = (momentId: string) => {
    const timeline = scrubberTimeline();
    const position = Math.max(
      1,
      (timeline?.moments?.findIndex(moment => moment.id === momentId) ?? 0) + 1,
    );
    setPendingBranchPoint({ position, momentId });
    setSelectedBranchId(null);
  };

  const handleStopFocusedSession = async () => {
    const sessionId = focusedSessionId();
    if (!sessionId || focusedSessionIsTerminal()) return;

    try {
      await apiClient.stopSession(sessionId);
    } catch (error) {
      console.error('Failed to stop session:', error);
    }
  };

  const handleSessionSelection = (value: string) => {
    setSelectedSessionId(value || null);
  };

  const handleBranchSelection = (value: string) => {
    setSelectedBranchId(value || null);
  };

  const updateFilePreview = (path: string, preview: FilePreviewState) => {
    setFilePreviews(current => ({ ...current, [path]: preview }));
  };

  const handleLoadFullFile = async (file: ModifiedFile) => {
    const sessionId = focusedSessionId();
    if (!sessionId || selectedBranchId()) return;

    updateFilePreview(file.path, { loading: true });
    try {
      const snapshotId = timelineSeek()?.snapshotId;
      const metadata = await apiClient.getSessionFileMetadata(
        sessionId,
        file.path,
        snapshotId ? { snapshotId } : undefined,
      );
      const document = await apiClient.readSessionFile(sessionId, file.path, {
        range: 'bytes=0-4095',
        ...(snapshotId ? { snapshotId } : {}),
      });
      const contentType = document.contentType ?? metadata.contentType;
      const binary = metadata.binary || !contentType?.startsWith('text/');
      const preview: FilePreviewState = {
        loading: false,
        metadata: {
          binary,
          snapshotId: document.snapshotId ?? metadata.snapshot.id,
        },
        bytesLoaded: document.contentLength ?? document.blob.size,
      };
      if (document.contentRange !== undefined) {
        preview.contentRange = document.contentRange;
      }
      if (contentType !== undefined) {
        preview.metadata!.contentType = contentType;
      }
      if (metadata.sizeBytes !== undefined) {
        preview.metadata!.sizeBytes = metadata.sizeBytes;
      }
      if (!binary) {
        preview.text = await document.blob.text();
      }
      updateFilePreview(file.path, preview);
    } catch (error) {
      updateFilePreview(file.path, {
        loading: false,
        error: error instanceof Error ? error.message : 'Failed to load file',
      });
    }
  };

  const triggerConversationDownload = (blob: Blob, filename: string) => {
    if (typeof window === 'undefined' || typeof document === 'undefined') return;
    const url = URL.createObjectURL(blob);
    const link = document.createElement('a');
    link.href = url;
    link.download = filename;
    link.rel = 'noopener';
    link.style.display = 'none';
    document.body.appendChild(link);
    link.click();
    document.body.removeChild(link);
    window.setTimeout(() => URL.revokeObjectURL(url), 100);
  };

  const handleConversationExport = async (format: ConversationExportDownloadFormat) => {
    const sessionId = focusedSessionId();
    if (!sessionId || exportingFormat() != null) return;

    setExportingFormat(format);
    setExportError(null);
    try {
      const document = await apiClient.exportConversationDocument(sessionId, format);
      triggerConversationDownload(document.blob, document.filename);
    } catch (error) {
      setExportError(error instanceof Error ? error.message : 'Export failed');
    } finally {
      setExportingFormat(null);
    }
  };

  // SSE-driven modified-file state. The ActivityTimeline component owns the
  // activity subscription, so the route must not mount a second timeline VM.
  const modifiedFilesResult = useModifiedFiles(liveFocusedSessionId, {
    autoSubscribe: true,
  });

  // Manager-follow-up: live agents row + chevron + popup at the breadcrumb tail.
  const managerFollowup = useManagerFollowup({ taskId: taskScopedId });

  // Sudo-broker approval (M5 auto-mount): polls the focused session's pending
  // privileged-command requests and surfaces the `SudoApprovalCard` whenever one
  // is live, removing it once every request is resolved.
  const sudoApprovals = useSudoApprovals({ sessionId: liveFocusedSessionId });

  // Egress (domain) broker approval (EG1 auto-mount): polls the focused
  // session's pending network-access requests and surfaces the
  // `DomainApprovalCard` whenever one is live, removing it once every request is
  // resolved. The analog of the sudo auto-mount above.
  const domainApprovals = useDomainApprovals({ sessionId: liveFocusedSessionId });

  // Moderated-driving suggestions (Session-Sharing M9 auto-mount): polls the
  // focused session's pending suggest-and-approve queue and surfaces the
  // `SuggestionCard` approver surface (inline approve / edit-and-approve /
  // dismiss) whenever a suggest-mode participant proposes a message, removing it
  // once every proposal is resolved. `suggestions.pendingCount()` feeds the
  // pending-proposal count indicator.
  const suggestions = useSuggestions({ sessionId: liveFocusedSessionId });

  // Interactive login request (M3 auto-mount): polls the durable login-request
  // stream and surfaces the blocked-bucket `LoginRequiredCard` — sorted ahead of
  // async feedback — whenever a `LoginRequest` for this task is pending, keeping
  // a just-completed request visible long enough to render its ✓ success state
  // in place. Cancelling withdraws the request (tearing down the surface).
  const loginRequests = useLoginRequests({ taskId: taskScopedId });

  const sessionInfos = createMemo((): SessionInfo[] => {
    const resp = taskSessionGraph();
    if (!resp) return [];
    return resp.sessions.map((s, idx): SessionInfo => {
      const base: SessionInfo = {
        id: s.id,
        name: taskSessionDisplayTitle(s, idx, 60),
        parentIds: s.parentSessionIds ?? [],
        depth: 0,
        status: s.status,
      };
      if (s.role) {
        base.role = s.role as NonNullable<SessionInfo['role']>;
      }
      if (s.continuesFrom !== undefined) {
        base.continuesFrom = s.continuesFrom;
      }
      if (s.iteration !== undefined) {
        base.iteration = s.iteration;
      }
      return base;
    });
  });

  const sessionGraph = createMemo(() => buildSessionGraph(sessionInfos()));
  const focusedTaskSession = createMemo(() => {
    const focused = focusedSessionId();
    if (!focused) return undefined;
    return sessionOptions().find(session => session.id === focused);
  });
  const focusedAgentLabel = createMemo(() => {
    const session = focusedTaskSession();
    const taskSessionLabel = session ? formatAgentLabel(taskSessionAgent(session)) : undefined;
    return taskSessionLabel ?? formatSessionAgentLabel(task()?.agent);
  });

  // Ctrl+M ("Message manager"): opens the popup and focuses its textarea.
  // Scoped to this route — installed onMount, removed onCleanup.
  onMount(() => {
    if (typeof window === 'undefined') return;
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && (e.key === 'm' || e.key === 'M')) {
        // Don't hijack Ctrl+M when the user is typing in a text field; the
        // browser already uses it for "add bookmark" / nothing meaningful in
        // editable contexts, but the principle of least surprise matters.
        const target = e.target;
        if (target instanceof window.HTMLElement) {
          const tag = target.tagName?.toLowerCase();
          if (tag === 'input' || tag === 'textarea' || target.isContentEditable) {
            return;
          }
        }
        e.preventDefault();
        managerFollowup.openPopup();
        // Focus on the next frame, after Solid has rendered the popup.
        queueMicrotask(() => managerFollowup.focusTextarea());
        return;
      }
      if (e.key === 'Escape' && managerFollowup.isPopupOpen()) {
        e.preventDefault();
        managerFollowup.closePopup();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    onCleanup(() => window.removeEventListener('keydown', onKeyDown));
  });

  // Focus the manager textarea whenever the popup transitions to open
  // (covers both the chevron click and the Ctrl+M shortcut).
  createEffect(() => {
    if (managerFollowup.isPopupOpen()) {
      queueMicrotask(() => managerFollowup.focusTextarea());
    }
  });

  // M5: Token usage accumulation from TurnComplete SSE events.
  // Subscribes to the same focused leaf session's SSE stream (deduplicated by SSE manager)
  // and publishes token snapshots to the TokenUsageContext for the Footer.
  useTokenUsage(liveFocusedSessionId);

  // Context files tracking from ContextFiles SSE events.
  // Subscribes to the same focused leaf session's SSE stream (deduplicated by SSE manager)
  // and maintains a ContextFilesVM for the sidebar panel.
  const contextFilesResult = useContextFiles(liveFocusedSessionId);
  const contextFilesGrouped = createMemo(() => {
    contextFilesResult.updateTrigger();
    return contextFilesResult.contextFiles().grouped;
  });
  const contextFilesTotalCount = createMemo(() => {
    contextFilesResult.updateTrigger();
    return contextFilesResult.contextFiles().totalCount;
  });

  // Breadcrumb management
  createEffect(() => {
    const currentTask = task();
    const currentTaskId = taskId();

    if (currentTaskId && currentTask) {
      setBreadcrumbs(
        buildTaskDetailsRouteBreadcrumbLabels({
          taskId: currentTaskId,
          workspaceName: workspaceName(),
        }).map(crumb =>
          crumb.kind === 'workspace'
            ? {
                label: crumb.label,
                onClick: () => navigate('/'),
              }
            : {
                label: crumb.label,
              },
        ),
      );
    } else {
      setBreadcrumbs([]);
    }
  });

  onCleanup(() => {
    setBreadcrumbs([]);
  });

  // Synchronize the search query and status filter with the ModifiedFilesVM.
  // The VM handles filtering/sorting internally, so we push filter state
  // into the VM and then read the filtered results back.
  createEffect(() => {
    const vm = modifiedFilesResult.modifiedFiles();
    vm.setFilterQuery(searchQuery());

    const status = statusFilter();
    // The VM uses a StatusFilter union type; 'all' is a valid value
    vm.setStatusFilter(status as StatusFilter);
  });

  /**
   * Whether the SSE-driven ModifiedFilesVM has any files.
   *
   * When the SSE connection is active and file_edit events have been
   * received, this will be true. For completed sessions or when no
   * file edits have arrived yet, this will be false and we fall back
   * to REST API diff data.
   */
  const hasLiveFiles = createMemo(() => {
    // Access the update trigger to establish a reactive dependency
    // so this memo re-evaluates when SSE events arrive
    modifiedFilesResult.updateTrigger();
    return modifiedFilesResult.modifiedFiles().hasFiles;
  });

  /**
   * The list of modified files to display, drawn from either live SSE
   * data or REST API diff data.
   *
   * When live SSE data is available (at least one file_edit event has
   * been received), uses the VM's filtered and sorted results. Otherwise,
   * applies the search query and status filter to diff-derived files.
   */
  const filteredModifiedFiles = createMemo((): ModifiedFile[] => {
    if (hasLiveFiles()) {
      // Use SSE-driven VM data (already filtered and sorted by the VM)
      modifiedFilesResult.updateTrigger(); // reactive dependency
      // The VM can report files before it has a filtered list (seen when a
      // task page is opened for a second session); treat that as none yet.
      return modifiedFilesResult.modifiedFiles().filteredFiles ?? [];
    }

    // Fallback: use diff-derived files or empty list
    const baseFiles = diffModifiedFiles() ?? [];
    return baseFiles.filter(matchesFileFilters);
  });

  const fileInspectionError = createMemo((): string | null => {
    if (hasLiveFiles() || filteredModifiedFiles().length > 0) return null;
    return sessionFilesError() ?? diffError();
  });

  const fileInspectionLoading = createMemo((): boolean => {
    if (hasLiveFiles() || (diffModifiedFiles()?.length ?? 0) > 0) return false;
    if (sessionFilesError() || diffError()) return false;
    return sessionFilesData.loading || diffData.loading;
  });

  const modifiedFilesEmptyState = createMemo(() =>
    fileInspectionEmptyState(fileInspectionError(), fileInspectionLoading()),
  );

  const handleFileClick = (filePath: string) => {
    const file =
      (diffModifiedFiles() ?? []).find(candidate => candidate.path === filePath) ??
      filteredModifiedFiles().find(candidate => candidate.path === filePath);
    if (file) {
      requestSessionFileDiff(file);
    }

    const anchorId = filePath.replace(/[^a-zA-Z0-9]/g, '-').toLowerCase();
    const element = document.getElementById(anchorId);

    if (element) {
      element.scrollIntoView({ behavior: 'smooth', block: 'start' });
    }
  };

  /**
   * Click-to-open handler wired to the activity timeline: a detected file-path
   * link opens the file in the diff sidebar (modified files) or read-only
   * (unmodified files). The decision + read-only fetch live in the shared
   * {@link createFileLinkOpener} helper so the route and its tests exercise the
   * same logic. No client-side path detection or per-click resolution
   * round-trip — the target comes from the executor's source map.
   */
  const handleOpenFileLink = createFileLinkOpener({
    getSessionId: () => focusedSessionId(),
    getSnapshotId: () => timelineSeek()?.snapshotId,
    isModified: target =>
      target.modifiedInSession === true ||
      (diffModifiedFiles() ?? []).some(candidate => candidate.path === target.path) ||
      filteredModifiedFiles().some(candidate => candidate.path === target.path),
    openDiff: path => handleFileClick(path),
    setReadonly: setOpenedReadonlyFile,
    describeError: describeApiError,
    api: apiClient,
  });

  // Smart links in the terminal (specs/WebUI-Terminal-Links.md). One resolver
  // per page (the page is keyed on the route's id, TDP-AREQ14), so its cache of
  // answers lives as long as the page. Paths resolve in the focused session's
  // workspace; `resolve-path` is skipped for a session whose machine withholds
  // its workspace (issues/2026-11-05-resolve-path-indexes-the-hub-for-a-direct-session).
  const terminalLinkResolver = new TerminalLinkResolver({
    viewedSessionId: () => focusedSessionId(),
    // Only the focused session's own data says whether its workspace is
    // withheld; while it is loading, `task()` may still be the previous one.
    canResolvePaths: () => {
      const session = task();
      return (
        session != null &&
        session.id === focusedSessionId() &&
        !(session.withheld ?? []).includes('workspace')
      );
    },
    snapshotId: () => timelineSeek()?.snapshotId,
    directory: () => terminalLinkDirectory.current(),
    refreshDirectory: () => terminalLinkDirectory.refresh(),
    ...terminalLinkLookups(apiClient),
  });
  // A file followed from the terminal shows the files sidebar, which the
  // Terminal view hides to make room for the grid (TLINK-AREQ3, TDP-AREQ10).
  const handleOpenTerminalFileLink = (target: LinkTarget) => {
    setFilesVisible(true);
    handleOpenFileLink(target);
  };

  const handleNavigateToFile = (direction: 'prev' | 'next', currentIndex: number) => {
    const files = filteredModifiedFiles();
    const targetIndex = direction === 'prev' ? currentIndex - 1 : currentIndex + 1;

    if (targetIndex >= 0 && targetIndex < files.length) {
      const targetFile = files[targetIndex];
      if (targetFile) {
        requestSessionFileDiff(targetFile);
        handleFileClick(targetFile.path);
      }
    }
  };

  onMount(() => {
    if (typeof window === 'undefined') return;

    const handleKeyDown = (event: KeyboardEvent) => {
      // An Esc already handled (a popup closing) is not a request to leave.
      if (event.key === 'Escape' && !event.defaultPrevented) {
        event.preventDefault();
        navigate('/');
      }
    };

    window.addEventListener('keydown', handleKeyDown);
    onCleanup(() => window.removeEventListener('keydown', handleKeyDown));
  });

  return (
    <Show
      when={task() || activeChatSession()}
      fallback={
        <Show
          when={!taskDetailsResolving()}
          fallback={<TaskDetailsLoadingState taskId={taskId()} />}
        >
          <TaskDetailsNotFoundState />
        </Show>
      }
    >
      <div
        class="flex h-full min-h-0 min-w-0 flex-col overflow-hidden bg-surface-page"
        data-testid="task-details"
        data-center-view={centerView()}
        data-session-status={focusedSessionStatus() ?? ''}
      >
        {/* Task detail header — SessionBreadcrumbs (with live agents row +
            Manager chevron + popup), feedback badge, semantic search. The
            breadcrumb and controls are separate flexible groups so long VM
            session ids can shrink or wrap without painting over neighbors. */}
        <div
          class="grid min-w-0 grid-cols-[auto_minmax(0,1fr)] items-center gap-x-2 gap-y-1 border-b border-bdr bg-surface-card px-2 py-1.5 sm:flex sm:flex-wrap sm:px-4 sm:py-2"
          data-testid="task-details-header"
        >
          <TaskDetailsSidebarToggleButton
            side="left"
            active={taskDetailsLayout().isTaskListVisible}
            onClick={() => setTaskListVisible(visible => !visible)}
          />
          <div class="min-w-0 overflow-hidden sm:min-w-[12rem] sm:flex-[1_1_18rem]">
            <SessionBreadcrumbs
              workspaceName={workspaceName()}
              sessionPath={[
                {
                  id: focusedSessionId() ?? taskId() ?? 'task',
                  name: promptDisplayTitle(
                    task()?.prompt,
                    `Task ${focusedSessionId() ?? taskId()}`,
                    80,
                  ),
                  isActive: true,
                },
              ]}
              sessions={sessionInfos()}
              sessionGraph={sessionGraph()}
              currentSessionId={focusedSessionId() ?? taskId() ?? ''}
              onNavigate={id => navigate(`/tasks/${id}`)}
              onWorkspaceClick={() => navigate('/')}
              activeAgents={managerFollowup.activeAgents()}
              focusedAgentId={managerFollowup.focusedAgentId()}
              isManagerPopupOpen={managerFollowup.isPopupOpen()}
              onFocusAgent={managerFollowup.setFocusedAgentId}
              onToggleManagerPopup={managerFollowup.togglePopup}
              onCloseManagerPopup={managerFollowup.closePopup}
              renderManagerPopup={() => {
                const mgr = managerFollowup.managerAgent();
                if (!mgr) return null;
                return (
                  <>
                    <ManagerPopupHeader
                      managerAgent={mgr}
                      onClose={() => managerFollowup.closePopup()}
                    />
                    <div class="p-2">
                      <InstructionsCard
                        onSubmit={text => {
                          void managerFollowup.submitManagerInstruction(text);
                        }}
                        onStop={() => console.log('[TaskDetails] Stop Manager')}
                        showModelSelector={true}
                        selectedModels={[{ model: 'Claude Opus 4.6', count: 1 }]}
                        onModelsChange={s => console.log('Manager models:', s)}
                        contextUsagePercent={28}
                        placeholder="Message the Manager. Supports @file and /workflow autocomplete, drag-drop attachments, model override."
                        registerPromptTextarea={el => managerFollowup.registerTextarea(el)}
                        submissionState={
                          managerFollowup.submissionState() === 'submitting'
                            ? 'submitting'
                            : managerFollowup.submissionState() === 'confirmed'
                              ? 'confirmed'
                              : 'idle'
                        }
                      />
                      <Show when={managerFollowup.submissionState() === 'error'}>
                        <div class="mt-1 px-1 text-[10px] text-red-400">
                          Failed to send: {managerFollowup.lastError()}
                        </div>
                      </Show>
                    </div>
                  </>
                );
              }}
            />
          </div>

          <div
            class="col-span-2 flex w-full min-w-0 flex-wrap items-center justify-start gap-1.5 sm:col-auto sm:w-auto sm:flex-[1_1_30rem] sm:justify-end sm:gap-2"
            data-testid="task-details-header-controls"
          >
            {/* Session-Analytics M4: session-health chips (halts prevented +
                changes recorded · disk). Halts deep-links to Session Analytics
                (SA M5 seam); changes opens the Snapshot Browser. */}
            <Show when={focusedAgentLabel()}>
              <span
                class="hidden flex-shrink-0 items-center gap-1 rounded border border-bdr-subtle bg-surface-hover px-2 py-1 text-xs font-medium text-secondary sm:inline-flex"
                title={`Agent: ${focusedAgentLabel()}`}
                data-testid="task-details-agent-badge"
              >
                <span class="text-muted">Agent</span>
                <span class="text-primary">{focusedAgentLabel()}</span>
              </span>
            </Show>

            <Show when={healthChips()}>
              <TaskHealthChips chips={healthChips()!} onActivate={handleHealthChipActivate} />
            </Show>

            <Show when={pendingFeedbackCount() > 0}>
              <FeedbackBadge
                pendingCount={pendingFeedbackCount()}
                onClick={() => setShowFeedbackPanel(!showFeedbackPanel())}
              />
              <span class="flex-shrink-0 text-xs text-muted">
                {pendingFeedbackCount()} pending feedback request
                {pendingFeedbackCount() > 1 ? 's' : ''}
              </span>
            </Show>

            <StartingPointSummary summary={startingPointSummary()} class="w-full sm:w-auto" />
            <ContextReconstructionHint
              hint={contextReconstructionHint()}
              class="w-full sm:w-auto"
            />
            <StartingPointMaintenanceStatus
              status={startingPointMaintenanceStatus()}
              class="w-full sm:w-auto"
            />
            <StartingPointImageGcStatus
              status={startingPointImageGcStatus()}
              class="w-full sm:w-auto"
            />

            <Show when={sessionOptions().length > 1}>
              <select
                class="min-w-0 flex-1 truncate rounded border border-bdr bg-surface-hover px-2 py-1 text-xs text-secondary focus:border-brand/50 focus:outline-none sm:w-56 sm:flex-none"
                value={focusedSessionId() ?? ''}
                title={focusedSessionId() ?? ''}
                onInput={event => handleSessionSelection(event.currentTarget.value)}
                onChange={event => handleSessionSelection(event.currentTarget.value)}
                data-testid="task-details-session-selector"
              >
                <For each={sessionOptions()}>
                  {session => (
                    <option value={session.id}>
                      {buildTaskDetailsSessionOptionLabel({
                        role: session.role,
                        id: session.id,
                      })}
                    </option>
                  )}
                </For>
              </select>
            </Show>

            <Show when={branchOptions().length > 0}>
              <select
                class="min-w-[8rem] max-w-48 flex-[1_1_10rem] truncate rounded border border-bdr bg-surface-hover px-2 py-1 text-xs text-secondary focus:border-brand/50 focus:outline-none"
                value={selectedBranchId() ?? ''}
                onInput={event => handleBranchSelection(event.currentTarget.value)}
                onChange={event => handleBranchSelection(event.currentTarget.value)}
                data-testid="task-details-branch-selector"
              >
                <option value="">Session diff</option>
                <For each={branchOptions()}>
                  {branch => <option value={branch.id}>{branch.name ?? branch.id}</option>}
                </For>
              </select>
            </Show>

            {/* Semantic index status badge */}
            <Show when={semanticIndexStatus()?.exists}>
              <span class="flex-shrink-0 text-xs text-muted" data-testid="semantic-index-badge">
                {semanticIndexStatus()!.documentCount ?? 0} docs
              </span>
            </Show>

            {/* Session-Sharing M7: Share control (mode/scope/TTL + Manage). */}
            <Show when={focusedSessionId()}>
              <ShareControl
                sessionId={focusedSessionId()!}
                sessionCompleted={isSessionCompleted(task()?.status)}
                policy={sharingPolicy()}
                client={apiClient}
                branchShare={{
                  ...(focusedTaskSession()?.agentharborfsBranchId
                    ? { branchId: focusedTaskSession()!.agentharborfsBranchId }
                    : {}),
                  ...(focusedTaskSession()?.headSnapshot?.id
                    ? { snapshotId: focusedTaskSession()!.headSnapshot!.id }
                    : {}),
                }}
              />
            </Show>

            <div class="hidden sm:contents" data-testid="open-ide-desktop-actions">
              <OpenInIdeButton
                taskId={taskId() ?? ''}
                session={task() ?? null}
                platformMode={capabilities().mode}
              />
            </div>

            <div
              class="hidden flex-shrink-0 items-center gap-1 sm:flex"
              data-testid="conversation-export-actions"
            >
              <ExportButton
                label="Markdown"
                testId="export-markdown-button"
                busy={exportingFormat() === 'markdown'}
                disabled={!focusedSessionId() || exportingFormat() != null}
                onClick={() => void handleConversationExport('markdown')}
              />
              <ExportButton
                label="HTML"
                testId="export-html-button"
                busy={exportingFormat() === 'html'}
                disabled={!focusedSessionId() || exportingFormat() != null}
                onClick={() => void handleConversationExport('html')}
              />
              <Show when={capabilities().pdfExport}>
                <ExportButton
                  label="PDF"
                  testId="export-pdf-button"
                  busy={exportingFormat() === 'pdf'}
                  disabled={!focusedSessionId() || exportingFormat() != null}
                  onClick={() => void handleConversationExport('pdf')}
                />
              </Show>
            </div>

            {/* The session's LLM traffic (specs/LLM-Traffic-Visualizer.md). */}
            <Show when={focusedSessionId()}>
              {sessionId => (
                <a
                  class="hidden flex-shrink-0 rounded px-2 py-1 text-xs text-secondary hover:bg-surface-hover sm:inline"
                  href={`/traffic/${encodeURIComponent(sessionId())}`}
                  data-testid="llm-traffic-link"
                >
                  LLM traffic
                </a>
              )}
            </Show>

            <Show when={exportError()}>
              <span class="text-xs text-status-error" data-testid="conversation-export-error">
                {exportError()}
              </span>
            </Show>

            {/* Semantic search toggle button */}
            <button
              onClick={() => setShowSemanticSearch(prev => !prev)}
              disabled={!workspacePath()}
              class={`flex-shrink-0 p-1.5 rounded transition-colors duration-200 ${
                workspacePath()
                  ? 'text-secondary hover:text-brand hover:bg-surface-hover cursor-pointer'
                  : 'text-muted cursor-not-allowed'
              }`}
              title={workspacePath() ? 'Semantic search' : 'No workspace path available'}
              aria-label="Toggle semantic search"
              data-testid="semantic-search-toggle"
            >
              <svg class="h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M21 21l-6-6m2-5a7 7 0 11-14 0 7 7 0 0114 0z"
                />
              </svg>
            </button>

            <TaskDetailsSidebarToggleButton
              side="right"
              active={taskDetailsLayout().isFilesVisible}
              onClick={() => setFilesVisible(visible => !visible)}
            />
          </div>
        </div>

        {/* Inbox Prioritization M5: the focused session's priority and
            warmth, and its inbox explanation while it waits. */}
        <Show when={focusedSessionId()} keyed>
          {sessionId => (
            <InboxItemStrip
              sessionId={sessionId}
              priority={task()?.priority}
              cacheWarmth={task()?.cacheWarmth}
            />
          )}
        </Show>

        {/* Semantic search panel overlay */}
        <SemanticSearchPanel
          isOpen={showSemanticSearch()}
          onClose={() => setShowSemanticSearch(false)}
          workspacePath={workspacePath()}
          indexStatus={semanticIndexStatus()}
        />
        <TaskDetailsShell
          class="flex-1"
          layout={taskDetailsLayout()}
          taskList={
            <>
              <div class="space-y-2 border-b border-bdr-subtle p-2">
                <button
                  type="button"
                  onClick={() => navigate('/')}
                  class="w-full flex items-center justify-center gap-2 rounded-lg border border-brand/15 bg-transparent px-3 py-2 text-xs font-medium text-brand/60 transition-colors hover:border-brand/30 hover:bg-brand/10 hover:text-brand"
                >
                  <svg class="h-3.5 w-3.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                    <path
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      stroke-width="2"
                      d="M12 4v16m8-8H4"
                    />
                  </svg>
                  New Task
                </button>
                <HistorySearch
                  value={sidebarSearchQuery()}
                  onChange={setSidebarSearchQuery}
                  facets={historyFacets()}
                />
              </div>
              <div class="flex-1 space-y-0.5 overflow-y-auto p-2">
                <Show when={historyStepUp()}>
                  {requirement => (
                    <StepUpPrompt
                      requirement={requirement()}
                      onGranted={() => {
                        setHistoryStepUp(null);
                        setHistoryReadGeneration(generation => generation + 1);
                      }}
                      onDismiss={() => setHistoryStepUp(null)}
                    />
                  )}
                </Show>
                <Show when={sidebarListStale() && !historySignInRequired() && !historyStepUp()}>
                  {/* TDP-AREQ12: a refused or failed read keeps the last good list and says so. */}
                  <div
                    role="status"
                    data-testid="sessions-list-stale"
                    class="mb-2 flex items-center justify-between gap-2 rounded-lg border border-bdr bg-surface-card px-3 py-2 text-xs text-secondary"
                  >
                    <span>{staleMessage(sidebarListStale()!.reason)}</span>
                    <button
                      type="button"
                      data-testid="sessions-list-retry"
                      class="rounded px-2 py-1 font-medium text-brand hover:bg-surface-hover"
                      onClick={() => setHistoryReadGeneration(generation => generation + 1)}
                    >
                      Retry
                    </button>
                  </div>
                </Show>
                <Show when={historySignInRequired()}>
                  <div
                    role="status"
                    data-testid="history-sign-in-required"
                    class="mb-2 rounded-lg border border-bdr bg-surface-card px-3 py-2 text-xs text-secondary"
                  >
                    <p class="font-medium text-primary">Sign in to see your history</p>
                    <p class="mt-1">
                      This window is not signed in to the Agent Harbor daemon, so it cannot show
                      past sessions and chats. Run <code class="font-mono">{SIGN_IN_COMMAND}</code>{' '}
                      in a terminal to open a signed-in window.
                    </p>
                  </div>
                </Show>
                <For each={filteredCodingTaskHistoryItems()}>
                  {item => <TaskListItem {...item} />}
                </For>
                <For each={sidebarChatHistoryItems()}>
                  {chatItem => {
                    const isSelected = () =>
                      selectedChatSessionId() === chatItem.id ||
                      activeChatSession()?.id === chatItem.id;
                    const accountLabel = () =>
                      chatItem.accountEmail || chatItem.profileName || null;
                    // Tag clicks add the tag as a filter (spec: "Clicking a
                    // provider or account tag on a sidebar item adds that
                    // filter"). The label shows the account email, else the
                    // browser profile, so the filter key follows suit.
                    const addTagFilter = (key: 'provider' | 'account' | 'profile', value: string) =>
                      setSidebarSearchQuery(query => addHistoryQueryFilterValue(query, key, value));
                    const addAccountFilter = () => {
                      if (chatItem.accountEmail) addTagFilter('account', chatItem.accountEmail);
                      else if (chatItem.profileName) addTagFilter('profile', chatItem.profileName);
                    };
                    const tagClass =
                      'relative z-10 cursor-pointer rounded hover:text-brand focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-brand/50';
                    return (
                      // The title button is stretched over the whole card
                      // (its ::after covers it), so the card selects on a
                      // click anywhere; the tag buttons sit above it.
                      <div
                        data-testid={`chat-history-sidebar-item-${chatItem.id}`}
                        data-session-kind="chat"
                        class={`relative w-full rounded-lg border px-3 py-2 text-left transition-colors duration-150 ${
                          isSelected()
                            ? 'border-brand/30 bg-surface-hover'
                            : 'border-transparent hover:bg-surface-hover/50'
                        }`}
                        title={chatItem.title}
                      >
                        <div class="flex min-w-0 items-center gap-2">
                          <span
                            class="h-2 w-2 flex-shrink-0 rounded-full bg-brand/70"
                            title="Chat session"
                          />
                          <button
                            type="button"
                            onClick={() => setSelectedChatSessionId(chatItem.id)}
                            aria-current={isSelected() ? 'page' : undefined}
                            class={`min-w-0 cursor-pointer truncate text-left font-mono text-xs after:absolute after:inset-0 after:rounded-lg focus-visible:outline-none ${
                              isSelected() ? 'text-primary' : 'text-secondary'
                            }`}
                          >
                            {chatItem.title}
                          </button>
                          <button
                            type="button"
                            onClick={() => addTagFilter('provider', chatItem.provider)}
                            title={`Filter by provider:${chatItem.provider.toLowerCase()}`}
                            class={`flex-shrink-0 border border-bdr-subtle bg-surface-hover px-1.5 py-0.5 text-[9px] font-medium uppercase tracking-wide text-muted ${tagClass}`}
                            data-testid={`chat-history-sidebar-provider-${chatItem.id}`}
                          >
                            {chatItem.provider}
                          </button>
                          <Show when={formatLastActivity(chatItem.updatedAt)}>
                            {label => (
                              <time
                                class="ml-auto flex-shrink-0 font-mono text-[10px] text-muted"
                                dateTime={chatItem.updatedAt}
                                title={`Last activity ${new Date(chatItem.updatedAt).toLocaleString()}`}
                                data-testid={`chat-history-sidebar-updated-${chatItem.id}`}
                              >
                                {label()}
                              </time>
                            )}
                          </Show>
                        </div>
                        <Show when={accountLabel()}>
                          <div class="mt-1 ml-4 flex min-w-0">
                            <button
                              type="button"
                              onClick={addAccountFilter}
                              title={
                                chatItem.accountEmail
                                  ? `Filter by account:${chatItem.accountEmail}`
                                  : `Filter by profile:${chatItem.profileName ?? ''}`
                              }
                              class={`truncate text-left font-mono text-[10px] text-muted ${tagClass}`}
                              data-testid={`chat-history-sidebar-account-${chatItem.id}`}
                            >
                              {accountLabel()}
                            </button>
                          </div>
                        </Show>
                        <Show when={chatItem.snippet}>
                          <div class="mt-1 ml-4 line-clamp-2 text-[10px] text-muted">
                            {chatItem.snippet}
                          </div>
                        </Show>
                      </div>
                    );
                  }}
                </For>
                <Show
                  when={
                    filteredCodingTaskHistoryItems().length === 0 &&
                    sidebarChatHistoryItems().length === 0
                  }
                >
                  <div class="px-3 py-4 text-center text-xs text-muted">No sessions loaded</div>
                </Show>
              </div>
              <Show when={milestoneProgress().hasData}>
                <div class="max-h-72 overflow-y-auto border-t border-bdr-subtle px-3 py-3">
                  <h3 class="mb-2 text-xs font-semibold uppercase tracking-wider text-secondary">
                    Milestone Progress
                  </h3>
                  <MilestoneDetailView data={milestoneData.latest ?? null} />
                </div>
              </Show>
            </>
          }
          center={
            <Show
              when={!activeChatSession()}
              fallback={
                <ChatConversationHistoryView
                  detail={activeChatSession()!}
                  onBackToCoding={task() ? () => setSelectedChatSessionId(null) : undefined}
                />
              }
            >
              <>
                <Show when={showFeedbackPanel() && pendingFeedbackItems().length > 0}>
                  <div class="max-h-[40vh] space-y-3 overflow-y-auto border-b border-bdr px-3 py-3">
                    <div class="flex items-center justify-between">
                      <h3 class="text-xs font-semibold uppercase tracking-wider text-status-warning">
                        Pending Feedback
                      </h3>
                      <button
                        type="button"
                        onClick={() => setShowFeedbackPanel(false)}
                        class="cursor-pointer text-xs text-muted hover:text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400"
                      >
                        Close
                      </button>
                    </div>
                    <For each={pendingFeedbackItems()}>
                      {item => (
                        <FeedbackResponse
                          feedbackId={item.id}
                          taskId={item.taskId}
                          feedbackType={item.type}
                          question={item.question}
                          {...(item.options != null ? { options: item.options } : {})}
                          {...(item.attachments != null ? { attachments: item.attachments } : {})}
                          {...(item.context != null ? { context: item.context } : {})}
                          {...(item.expiresAt != null ? { expiresAt: item.expiresAt } : {})}
                          {...(item.links?.content != null
                            ? { contentUrl: item.links.content }
                            : {})}
                          onRespond={handleFeedbackRespond}
                        />
                      )}
                    </For>
                  </div>
                </Show>
                <Show when={scrubberTimeline()}>
                  {timeline => (
                    <div class="hidden border-b border-bdr px-3 py-3 sm:block">
                      <SessionTimelineScrubber
                        timeline={timeline()}
                        onMomentClick={momentId => void handleScrubberMomentClick(momentId)}
                        onCreateBranch={handleScrubberBranch}
                        disabled={timelineBusyMoment() !== null || sessionTimelineData.loading}
                      />
                      <Show when={timelineSeek()}>
                        {seek => (
                          <div
                            class="mt-2 truncate text-[11px] text-muted"
                            data-testid="timeline-seek-readonly"
                            title={seek().mountPath}
                          >
                            Read-only snapshot {seek().snapshotId}
                          </div>
                        )}
                      </Show>
                    </div>
                  )}
                </Show>
                <Show
                  when={
                    clientMounted() &&
                    focusedSessionId() !== undefined &&
                    focusedSessionStatus() !== undefined
                  }
                >
                  {/* M8 — Activity ⇄ Terminal center-panel switch. */}
                  <div
                    class="flex items-center gap-1 border-b border-bdr bg-surface-card px-2 py-1"
                    role="tablist"
                    aria-label="Center panel view"
                    data-testid="center-view-tabs"
                  >
                    <button
                      type="button"
                      role="tab"
                      aria-selected={centerView() === 'activity'}
                      data-testid="center-view-tab-activity"
                      onClick={() => switchCenterView('activity')}
                      class={`rounded px-2 py-1 text-xs font-medium transition-colors ${
                        centerView() === 'activity'
                          ? 'bg-brand/15 text-brand'
                          : 'text-secondary hover:text-primary'
                      }`}
                    >
                      Activity
                    </button>
                    <button
                      type="button"
                      role="tab"
                      aria-selected={centerView() === 'terminal'}
                      data-testid="center-view-tab-terminal"
                      onClick={() => switchCenterView('terminal')}
                      class={`rounded px-2 py-1 text-xs font-medium transition-colors ${
                        centerView() === 'terminal'
                          ? 'bg-brand/15 text-brand'
                          : 'text-secondary hover:text-primary'
                      }`}
                    >
                      Terminal
                    </button>
                    <Show when={centerView() === 'terminal' && !terminalEnded()}>
                      <button
                        type="button"
                        aria-pressed={terminalWatchOnly()}
                        data-testid="terminal-watch-only-toggle"
                        title="Watch the terminal without typing into it"
                        onClick={() => setTerminalWatchOnly(value => !value)}
                        class={`ml-auto rounded px-2 py-1 text-xs font-medium transition-colors ${
                          terminalWatchOnly()
                            ? 'bg-amber-500/15 text-amber-300'
                            : 'text-secondary hover:text-primary'
                        }`}
                      >
                        Watch only
                      </button>
                    </Show>
                  </div>
                  {/* TDP-AREQ11: both views stay mounted; the other one is hidden and inert. */}
                  <div
                    class="flex min-h-0 flex-1 flex-col"
                    classList={{ hidden: centerView() === 'terminal' }}
                    data-testid="center-view-activity-host"
                    ref={hiddenWhen(() => centerView() === 'terminal')}
                    aria-hidden={centerView() === 'terminal' ? 'true' : undefined}
                  >
                    <Show when={focusedSessionId()} keyed>
                      {ownerSessionId => (
                        <ActivityTimeline
                          sessionId={ownerSessionId}
                          sessionStatus={focusedSessionStatus()!}
                          initialEvents={initialActivityEvents}
                          initialEventsOwnerSessionId={initialActivityEventsOwnerSessionId}
                          class="min-h-0 flex-1"
                          onAnswerQuestion={answerOwnedQuestion(
                            ownerSessionId,
                            focusedSessionId,
                            // A stopped (dormant) session's question is still
                            // answered here; answering resumes it
                            // (Agent-Question-Automation, inbox-on-stop).
                            () =>
                              focusedSessionIsTerminal() && focusedSessionStatus() !== 'stopped',
                            (session, request, answer) =>
                              apiClient.answerQuestion(session, request, answer),
                          )}
                          onHeroStop={handleStopFocusedSession}
                          onSessionTerminal={() =>
                            setStreamTerminalSessionId(focusedSessionId() ?? null)
                          }
                          onBranch={handleTimelineBranch}
                          onOpenFileLink={handleOpenFileLink}
                          {...(timelineFocusMoment() !== undefined
                            ? { focusTimestampMs: timelineFocusMoment()! }
                            : {})}
                        />
                      )}
                    </Show>
                  </div>
                  <Show when={terminalOpened()}>
                    <div
                      class="min-h-0 flex-1 overflow-auto"
                      classList={{ hidden: centerView() !== 'terminal' }}
                      ref={hiddenWhen(() => centerView() !== 'terminal')}
                      aria-hidden={centerView() !== 'terminal' ? 'true' : undefined}
                      data-testid="center-view-terminal"
                      data-terminal-grid-cols={terminalGrid().cols}
                      data-terminal-grid-rows={terminalGrid().rows}
                      data-terminal-scroll={terminalViewLayout().scroll ? 'true' : 'false'}
                      data-terminal-letterbox={terminalViewLayout().letterbox ? 'true' : 'false'}
                      style={{
                        'min-width': `${terminalViewLayout().desiredCenterWidthPx}px`,
                      }}
                    >
                      {/* Remounted when the session ends while it is shown (the
                        live socket is replaced by the recording playback) and
                        when the viewer switches to watching only (the socket is
                        reopened as an observer). */}
                      <Show
                        when={
                          terminalRecordingUrl()
                            ? 'recording'
                            : terminalReadOnly()
                              ? 'live-read-only'
                              : 'live'
                        }
                        keyed
                      >
                        <TerminalPanel
                          sessionId={focusedSessionId()!}
                          wsUrl={terminalWsUrl()}
                          recordingUrl={terminalRecordingUrl()}
                          readOnly={terminalReadOnly()}
                          {...(terminalWatchOnly() && !terminalEnded()
                            ? {
                                readOnlyReason:
                                  'Watching only: what you type is not sent to the session.',
                              }
                            : {})}
                          initialCols={terminalGrid().cols}
                          initialRows={terminalGrid().rows}
                          onGrid={grid => setTerminalGrid(grid)}
                          spans={terminalLinkSpans()}
                          onOpenFileLink={handleOpenTerminalFileLink}
                          linkResolver={terminalLinkResolver}
                          onOpenSession={id =>
                            navigate(withSidebarQuery(`/tasks/${encodeURIComponent(id)}`))
                          }
                          // onWarmSession: the warm-item cache of TDP-AREQ1 plugs in here.
                          onRecordingWithoutTerminal={() => setRecordingHadNoTerminal(true)}
                        />
                      </Show>
                    </div>
                  </Show>
                </Show>
                <Show when={loginRequests.hasPending()}>
                  <div class="border-t border-bdr px-3 py-2" data-testid="login-required-host">
                    <LoginRequiredCard
                      vm={loginRequests.vm}
                      revision={loginRequests.requests}
                      onCancelled={() => loginRequests.sync()}
                      onResolved={() => loginRequests.sync()}
                    />
                  </div>
                </Show>
                <Show when={sudoApprovals.hasPending()}>
                  <div class="border-t border-bdr px-3 py-2" data-testid="sudo-approval-host">
                    <SudoApprovalCard
                      vm={sudoApprovals.vm}
                      onResolved={() => sudoApprovals.sync()}
                    />
                  </div>
                </Show>
                <Show when={domainApprovals.hasPending()}>
                  <div class="border-t border-bdr px-3 py-2" data-testid="domain-approval-host">
                    <DomainApprovalCard
                      vm={domainApprovals.vm}
                      onResolved={() => domainApprovals.sync()}
                    />
                  </div>
                </Show>
                <Show when={suggestions.hasPending()}>
                  <div class="border-t border-bdr px-3 py-2" data-testid="suggestion-host">
                    <SuggestionCard
                      vm={suggestions.vm}
                      revision={suggestions.suggestions}
                      onResolved={() => suggestions.sync()}
                    />
                  </div>
                </Show>
                {/*
                  TDP-AREQ4: in the Terminal view the agent's native TUI has its own
                  input box, so this card is hidden and inert (it stays mounted, so
                  a half-typed instruction survives a tab switch) and gives its
                  space to the terminal.
                */}
                <div
                  class="border-t border-bdr"
                  classList={{
                    'hidden sm:block': centerView() !== 'terminal',
                    hidden: centerView() === 'terminal',
                  }}
                  data-testid="instructions-card-host"
                  ref={hiddenWhen(() => centerView() === 'terminal')}
                  aria-hidden={centerView() === 'terminal' ? 'true' : undefined}
                >
                  <InstructionsCard
                    onSubmit={text => void handleSubmitPrompt(text)}
                    onStop={() => void handleStopFocusedSession()}
                    isProcessing={false}
                    isForkMode={pendingBranchPoint() !== null}
                    {...(pendingBranchPoint() !== null
                      ? { placeholder: 'Continue from selected timeline moment...' }
                      : {})}
                    submissionState={promptSubmissionState()}
                  />
                </div>
              </>
            </Show>
          }
          files={
            <>
              <ModifiedFiles
                files={filteredModifiedFiles()}
                searchQuery={searchQuery()}
                onSearchChange={setSearchQuery}
                statusFilter={statusFilter()}
                onStatusFilterChange={setStatusFilter}
                onFileSelect={file => handleFileClick(file.path)}
                emptyMessage={modifiedFilesEmptyState().message}
                emptyTone={modifiedFilesEmptyState().tone}
                comparisonNote={sessionFilesComparisonNote()}
              />
              <ContextFilesPanel
                grouped={contextFilesGrouped()}
                totalCount={contextFilesTotalCount()}
              />
              <Show when={openedReadonlyFile()}>
                {opened => (
                  <OpenedFileReadonly
                    opened={opened()}
                    onClose={() => setOpenedReadonlyFile(null)}
                  />
                )}
              </Show>
              <Show when={displayedDiffSummary()}>
                {summary => <TaskDiffSummary data={summary()} />}
              </Show>
              <div class="min-h-0 flex-1 overflow-y-auto">
                <For each={filteredModifiedFiles()}>
                  {(file, index) => (
                    <FileDiff
                      file={file}
                      index={index()}
                      totalFiles={filteredModifiedFiles().length}
                      onNavigate={handleNavigateToFile}
                      diffContent={getDiffForFile(file.path)}
                      diffState={getDiffStateForFile(file.path)}
                      {...(sessionFileBrowsingAvailable()
                        ? { onLoadDiff: requestSessionFileDiff }
                        : {})}
                      {...(filePreviews()[file.path] !== undefined
                        ? { preview: filePreviews()[file.path] }
                        : {})}
                      {...(!selectedBranchId() ? { onLoadFullFile: handleLoadFullFile } : {})}
                    />
                  )}
                </For>
              </div>
            </>
          }
        />

        {/* Session-Analytics M4: AgentHarborFS Snapshot Browser recorded-changes
            management surface, opened by the "changes recorded" chip. Reclaim
            updates the footprint override so the header chip refreshes live. */}
        <Show when={showSnapshotBrowser()}>
          <div
            class="fixed inset-0 z-40 flex items-center justify-center bg-black/60 p-6"
            data-testid="snapshot-browser-overlay"
          >
            <div class="max-h-[85vh] w-full max-w-3xl overflow-y-auto rounded-xl border border-bdr-subtle bg-surface-page p-5 shadow-2xl">
              <div class="mb-4 flex items-center justify-between">
                <h3 class="text-sm font-semibold text-heading">Recorded changes</h3>
                <button
                  type="button"
                  class="rounded px-2 py-1 text-xs text-secondary transition-colors hover:text-heading"
                  data-testid="snapshot-browser-close"
                  onClick={() => setShowSnapshotBrowser(false)}
                >
                  Close
                </button>
              </div>
              <SnapshotBrowser
                snapshots={sessionFsSnapshotsToBrowserSnapshots(
                  recordedChanges(),
                  focusedSessionId() ?? '',
                )}
                branches={agentHarborFsBranchesToBrowserBranches(branchOptions())}
                providerStatus={sessionFsSnapshotsToProviderStatus(
                  recordedChanges(),
                  sessionFootprint()?.snapshotCount,
                )}
                recordedChanges={recordedChanges()}
                {...(sessionFootprint() ? { footprint: sessionFootprint()! } : {})}
                onReclaim={handleReclaimSnapshots}
                onFootprintChange={footprint => {
                  setFootprintOverride(footprint);
                  void refetchSessionFsSnapshots();
                }}
              />
            </div>
          </div>
        </Show>
      </div>
    </Show>
  );
}
