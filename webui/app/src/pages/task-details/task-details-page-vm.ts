/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task details page ViewModel (specs/WebUI-Testing-Architecture.md,
 * WTA-AREQ3 and WTA-AREQ8). It holds the page's state, derived values and
 * actions; `TaskDetailsPageView` renders from it and nothing else. Extracted
 * mechanically from the route component so behaviour is unchanged.
 */

import type { StepUpRequirement } from '../../lib/data-access';
import { sortByLastActivity } from '../../lib/chat-history-time';
import {
  createSignal,
  createMemo,
  createResource,
  createEffect,
  on,
  untrack,
  onCleanup,
  onMount,
  type Accessor,
  type Setter,
} from 'solid-js';
import {
  historyQueryToRestParams,
  parseHistoryQuery,
} from '@agent-harbor/webui-shared/lib/history-query';
import {
  emptyHistoryFacets,
  type HistoryFacets,
} from '@agent-harbor/webui-shared/lib/history-completion';
import { historyQueryAdmitsLocalCodingSession } from '@agent-harbor/webui-shared/lib/history-query-edit';
import { isServer } from 'solid-js/web';
import { isTerminalStatus } from '@agent-harbor/sse-client';
import { normalizeLinkSpans } from '@agent-harbor/webui-shared/lib/linkify';
import { sessionHandleDisplay } from '@agent-harbor/webui-shared/lib/session-handle';
import { StatusChipsVM } from '@agent-harbor/webui-shared/viewmodel/status-chips-vm';
import { ContextBreakdownVM } from '@agent-harbor/webui-shared/viewmodel/context-breakdown-vm';
import {
  SPAN_TERMINAL,
  type LinkSpan,
  type LinkTarget,
} from '@agent-harbor/webui-shared/lib/hit-test';
import { ApiClientError, isLinkSpansEvent } from '@agent-harbor/rest-client';
import type { ModifiedFile } from '../../components/task-details/file-types';
import { createFileLinkOpener, type OpenedReadonlyFile } from '../../lib/file-link-opener';
import { terminalLinkLookups } from '../../lib/terminal-link-rest';
import { TerminalLinkResolver } from '../../lib/terminal-smart-links';
import {
  sessionPtyUrlFromEventsUrl,
  type TerminalGridSize,
} from '../../components/task-details/TerminalPanel';
import { computeTerminalViewLayout, type CellMetrics } from '../../lib/terminal-layout';
import { createRelayedPanel, relayedPanelErrorText } from '../../lib/relayed-panel';
import {
  createSidebarStateStore,
  type SidebarStateStore,
  type SidebarStateStorage,
} from '../../lib/sidebar-state';
import { type FilePreviewState } from '../../components/task-details/FileDiff';
import { sharingPolicyFromCapabilities } from '../../components/task-details/ShareControl';
import {
  countPreventedHaltEvents,
  deriveTaskHealthChips,
  type HealthChipNavIntent,
  type PreventedHaltSourceEvent,
} from '../../viewmodel/task-health-chips-vm';
import { type TaskListItemProps } from '../../components/task-details/TaskListItem';
import { useModifiedFiles } from '../../hooks/useModifiedFiles';
import { useContextFiles } from '../../hooks/useContextFiles';
import { useTokenUsage } from '../../hooks/useTokenUsage';
import { useManagerFollowup } from '../../hooks/useManagerFollowup';
import {
  fileInspectionEmptyState,
  sessionFilesErrorText,
} from '../../lib/session-inspection-errors';
import { timelineMomentsToSessionEvents } from '../../lib/session-timeline-events';
import { useSudoApprovals } from '../../hooks/useSudoApprovals';
import { useDomainApprovals } from '../../hooks/useDomainApprovals';
import { useSuggestions } from '../../hooks/useSuggestions';
import { useApprovalRequests } from '../../hooks/useApprovalRequests';
import { useLoginRequests } from '../../hooks/useLoginRequests';
import type { StatusFilter } from '../../viewmodel/modified-files-vm';
import { TaskDetailsLayoutVM } from '../../viewmodel/task-details-layout-vm';
import { centerViewFor, sessionHasTerminal, type CenterView } from '../../viewmodel/center-view-vm';
import type { DiffSummaryStats } from '../../viewmodel/task-diff-summary-vm';
import { MilestoneProgressVM } from '../../viewmodel/milestone-progress-vm';
import type { Milestone } from '../../viewmodel/milestone-vm';
import type { SessionTimeline as ScrubberTimeline } from '../../viewmodel/timeline-vm';
import type {
  FeedbackResponseItem,
  ConversationExportDownloadFormat,
  AgentHarborFsBranchInfo,
  AgentHarborFsBranchDiffResponse,
  SessionDiffResponse,
  SessionFileMetadata,
  SemanticSearchStatusResponse,
  Session,
  SessionEvent,
  SnapshotDiffFileStat,
  SnapshotDiffResponse,
  SessionTimelineResponse,
  SessionFsSnapshot,
  SessionSnapshotFootprint,
  SessionStatus,
  TaskSessionsResponse,
} from '../../lib/api';
import type { SessionInfo } from '../../viewmodel/session-breadcrumbs-vm';
import { buildSessionGraph } from '../../viewmodel/session-breadcrumbs-vm';
import {
  buildStandaloneSessionDagFromSessionList,
  resolveSelectedLeafSessionId,
} from '../../viewmodel/task-details-session-resolution-vm';
import { buildTaskDetailsStartingPointSummary } from '../../viewmodel/task-details-starting-point-summary-vm';
import { buildTaskDetailsContextReconstructionHint } from '../../viewmodel/task-details-context-reconstruction-vm';
import { sessionUpgradeState } from '../../viewmodel/session-upgrade-state-vm';
import { buildTaskDetailsStartingPointMaintenanceStatus } from '../../viewmodel/task-details-starting-point-maintenance-vm';
import { buildTaskDetailsStartingPointImageGcStatus } from '../../viewmodel/task-details-starting-point-image-gc-vm';
import {
  isTaskDetailsRouteResolving,
  resolveTaskScopedRouteId,
} from '../../viewmodel/task-details-task-scope-vm';
import { getRepoName, promptDisplayTitle } from '../../viewmodel/session-card-vm';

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
    case 'interrupted':
    case 'pausing':
    case 'resuming':
    case 'paused_by_budget':
      // A budget pause is a pause (Spend Circuit-Breakers M5).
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
    case 'interrupted':
    case 'completed':
    case 'failed':
    case 'cancelled':
    case 'finished':
    case 'reclaimed':
    case 'paused_by_budget':
      // Spend Circuit-Breakers M5: the page shows the budget approval card
      // for `paused_by_budget`.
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

/** The HTTP status of a failed API call, when it has one. */
function errorStatus(error: unknown): number | undefined {
  return error instanceof ApiClientError ? error.status : undefined;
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
 * `TaskDetailsLoadingPageView` alike — while `GET /sessions/{id}` was pending.
 * Measured from a Playwright trace: with that request held for 9.2s the page
 * stayed completely blank for the entire window (screencast frames stop and
 * only resume after the response lands) and neither `task-details-loading`
 * nor "Task not found" ever entered the DOM.
 *
 * Spec: `specs/WebUI-PRD.md` expects a loading state while the task
 * resolves, not a blank page.
 */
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
import { getAppMenuSections } from '../../lib/nav-registry';
import { scrollToAnchor } from '../../lib/scroll-to-anchor';
import { buildActivityStripInput, momentMs } from '../../lib/activity-strip-input';
import type { ActivityEvent, ActivityLink } from '../../viewmodel/activity-strip-vm';
import { HistoryReadRefused } from './history-types';
import type { ChatHistorySessionDetailDto, ChatHistorySessionItemDto } from './history-types';
import type { TaskDetailsServices } from './services';

/**
 * What the viewer chose, which holds for every task page (TDP-AREQ1: a warm page must
 * look the way the page they leave does): the Activity or Terminal view they picked and
 * whether the sessions sidebar is open. Pages kept side by side share one of these.
 */
export interface TaskDetailsViewerState {
  centerViewChoice: [Accessor<CenterView | null>, Setter<CenterView | null>];
  taskListVisible: [Accessor<boolean>, Setter<boolean>];
  /** The per-session sidebar state (PLB-AREQ8), kept above the page. */
  sidebars: SidebarStateStore;
}

/**
 * The viewer's choices, started from the remembered view. The sidebar state is
 * loaded from the browser's `sessionStorage` (or `storage`), so a page rebuilt
 * from this state keeps the sidebars the viewer had.
 */
export function createTaskDetailsViewerState(
  services: Pick<TaskDetailsServices, 'preferences'>,
  taskListVisible = true,
  storage?: SidebarStateStorage | undefined,
): TaskDetailsViewerState {
  return {
    centerViewChoice: createSignal<CenterView | null>(services.preferences.readCenterView()),
    taskListVisible: createSignal(taskListVisible),
    sidebars: createSidebarStateStore(storage),
  };
}

/** How long a read of the sidebar's session list is reused when a page is shown again. */
const SIDEBAR_LIST_MAX_AGE_MS = 60_000;

/**
 * How often the focused session is read again while it shows `reconnecting`:
 * the daemon restarted and the session's recorder is expected back within
 * seconds, after which the badge must go.
 */
const RECONNECTING_RECHECK_MS = 3_000;

/** Where the page starts; a story or a test opens it collapsed, a viewer toggles it later. */
export interface TaskDetailsPageOptions {
  /** The choices shared with the other pages kept mounted; a page on its own keeps its own. */
  viewer?: TaskDetailsViewerState;
  taskListVisible?: boolean;
  filesVisible?: boolean;
  /** The sidebar shown at the full width when the page opens (a story's wide Files view). */
  expanded?: 'left' | 'right' | null;
  /** Whether the Files view's file list opens pinned beside the diff. */
  filesListPinned?: boolean;
  /**
   * Whether this is the page on screen (TDP-AREQ1). A warm page, kept mounted
   * off-screen so that Next is a visibility swap, answers no window shortcut
   * and leaves the shared state (the inbox "seen" mark, the URL query) alone.
   * Default: always active.
   */
  active?: () => boolean;
}

/**
 * The list a memo holds, or none when the memo has not run yet. Solid defers the
 * first run of a memo created while a transition is pending (a client-side
 * route change, which is how Next opens a page, TDP-AREQ14), and a memo read
 * before it ran is `undefined` whatever its type says. A memo that reads another
 * memo's list goes through here, so a page opened by a route change builds
 * instead of failing on `.length` of nothing.
 */
function settledList<T>(read: () => T[]): T[] {
  return (read() as T[] | undefined) ?? [];
}

export function createTaskDetailsPageVM(
  services: TaskDetailsServices,
  options: TaskDetailsPageOptions = {},
) {
  const active = options.active ?? (() => true);
  const params = {
    get id() {
      return services.router.routeId();
    },
  } as Record<string, string | undefined>;
  const navigate = services.router.navigate;
  const { capabilities } = services.platform;
  // Every navigation destination, for the hamburger menu (TDP-AREQ8), and Sign out when the
  // browser is signed in to a hub (WSIGN-AREQ3), as the app's Navbar builds it.
  const menuSections = createMemo(() =>
    getAppMenuSections(capabilities(), {
      signedInToHub: services.platform.signedInToHub?.() ?? false,
    }),
  );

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
  const [isTaskListVisible, setTaskListVisible] =
    options.viewer?.taskListVisible ?? createSignal(options.taskListVisible ?? true);
  // The files sidebar is per session and lives in the store the viewer owns, above
  // the page (PLB-AREQ8): a remount or a task switch keeps it. The page option is
  // only the answer for a session the store has never seen.
  const sidebars: SidebarStateStore = options.viewer?.sidebars ?? createSidebarStateStore();
  const sidebarSessionKey = (): string => focusedSessionId() ?? browserTaskId() ?? '';
  const isFilesVisible = (): boolean => {
    const stored = sidebars.entries()[sidebarSessionKey()];
    return stored ? stored.filesVisible : (options.filesVisible ?? true);
  };
  const setFilesVisible = (next: boolean | ((previous: boolean) => boolean)): void => {
    const key = sidebarSessionKey();
    const value = typeof next === 'function' ? next(isFilesVisible()) : next;
    sidebars.update(key, { filesVisible: value });
  };
  // The sidebar widened to the full width (the shell's resizable mode, as on the
  // home page): the Files view's diff then reflows to the page's width.
  const [expandedSidebar, setExpandedSidebar] = createSignal<'left' | 'right' | null>(
    options.expanded ?? null,
  );
  const toggleFilesFullWidth = () => {
    if (expandedSidebar() !== 'right') setFilesVisible(true);
    setExpandedSidebar(side => (side === 'right' ? null : 'right'));
  };
  const [promptSubmissionState, setPromptSubmissionState] = createSignal<
    'idle' | 'submitting' | 'unconfirmed' | 'confirmed'
  >('idle');
  const [exportingFormat, setExportingFormat] = createSignal<PageExportFormat | null>(null);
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
  // Session-Analytics M4: recorded-changes browser panel (opened by the
  // "N changes recorded · S MB" chip) and a live footprint override applied
  // after a reclaim so the header chip updates without a refetch.
  const [showSnapshotBrowser, setShowSnapshotBrowser] = createSignal(false);
  const [footprintOverride, setFootprintOverride] = createSignal<SessionSnapshotFootprint | null>(
    null,
  );
  // A function, not a memo: the files visibility depends on the focused session, which
  // is defined further down, so it must not be read while the page is being built.
  // Reads inside the View stay reactive.
  const taskDetailsLayout = () =>
    new TaskDetailsLayoutVM({
      initialTaskListVisible: isTaskListVisible(),
      initialFilesVisible: isFilesVisible(),
    });

  // M8 — center-panel view switch (Activity ⇄ Terminal), mirroring the TUI
  // native-TUI ⇄ Activity switch. It changes the center column only: the
  // sidebars are left as the viewer has them (TDP-AREQ16). We never resize the
  // shared agent PTY to fit; the terminal pane follows its column (TDP-AREQ10).
  //
  // Which view shows is derived (`center-view-vm`): the Terminal for a session
  // that has one, unless the viewer chose Activity, whose choice is kept per
  // browser. The effect that applies it is below, where `task` is known.
  const [centerViewChoice, setCenterViewChoice] =
    options.viewer?.centerViewChoice ??
    createSignal<CenterView | null>(services.preferences.readCenterView());
  // Set when an ended session's recording played back without a byte of
  // terminal output: it has nothing to show in the Terminal view.
  const [recordingHadNoTerminal, setRecordingHadNoTerminal] = createSignal(false);
  const [centerView, setCenterView] = createSignal<CenterView>('activity');
  // TDP-AREQ11: the terminal is created the first time the Terminal view is shown
  // and then kept (hidden, not destroyed) so switching back and forth is a
  // visibility swap and the xterm instance and its socket survive.
  const [terminalOpened, setTerminalOpened] = createSignal(false);
  createEffect(() => {
    // A warm page (TDP-AREQ1) opens its terminal too, as a follower (the View keeps
    // its input off until the page is shown), so switching to it is instant.
    if (centerView() === 'terminal') setTerminalOpened(true);
  });
  const [terminalGrid, setTerminalGrid] = createSignal<TerminalGridSize>({ cols: 80, rows: 24 });
  // This viewer's size (the whole cells its terminal pane holds at the fixed font),
  // reported to the terminal sizing work (TDP-AREQ10). Null until a pane is measured.
  // This page's root element, set by the View: anchors are looked up inside it.
  const [pageRoot, setPageRoot] = createSignal<HTMLElement | undefined>(undefined);
  const [terminalViewerSize, setTerminalViewerSize] = createSignal<TerminalGridSize | null>(null);
  // Legible monospace cell metrics used to size the center column to the grid.
  // (Deterministic default; real per-glyph measurement would refine this but is
  // not needed for the layout policy.)
  const TERMINAL_CELL_METRICS: CellMetrics = { cellWidthPx: 8, cellHeightPx: 17 };

  // The centre column's width, estimated from the sidebars as they are: 640 px
  // beside an open files sidebar (384 px), and that width again when it is closed.
  // The real column is flex; this only decides the scale and scroll hints.
  // A function, not a memo, for the same reason as `taskDetailsLayout`: it reads the
  // files visibility of the focused session, which is not defined yet at this point.
  const terminalViewLayout = () =>
    computeTerminalViewLayout({
      grid: terminalGrid(),
      metrics: TERMINAL_CELL_METRICS,
      availableWidthPx: isFilesVisible() ? 640 : 640 + 384,
    });

  // TDP-AREQ16: the switch changes the centre column only. The sidebars keep
  // their visibility, the file open in them and their scroll, and the switch
  // fetches nothing for them, so it never writes the sidebar state.
  const applyCenterView = (next: CenterView) => {
    if (next === centerView()) return;
    setCenterView(next);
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
        return await services.api.getTaskSessions(id);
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

  // The session list is read only to draw the session's descendants (the session selector, the
  // leaf to focus). The page never waits on it: the session itself is fetched on its own and
  // shows first, and a slow list (200 sessions took 9 s on macOS) fills the graph in afterwards.
  // It is a plain signal, not a resource: reading a pending resource's value would suspend the
  // page, which is the very wait this avoids.
  const standaloneSessionGraphSource = createMemo(() => {
    const id = browserTaskId();
    if (!id || taskSessionsResolving()) return undefined;
    const taskSessions = taskSessionsData.latest;
    if ((taskSessions?.sessions?.length ?? 0) > 0) return undefined;
    return id;
  });
  const [standaloneSessionGraph, setStandaloneSessionGraph] =
    createSignal<TaskSessionsResponse | null>(null);
  // The graph is dropped only when the route moves to another session. A refetch of the task's
  // sessions (after a branch is made) flips the source off and on again for the same id, and the
  // graph already drawn stays while the list is read again.
  let graphFor: string | undefined;
  // Once the operator has acted on the page before the list returns (a click, a key, a scroll, a
  // branch point, a timeline seek), focus stays on the session they are looking at: the late list
  // may still fill the selector in but never moves the page under their hands. Per route id.
  const [focusLocked, setFocusLocked] = createSignal(false);
  const noteUserActivity = () => {
    if (standaloneSessionGraph() === null && standaloneSessionGraphSource() !== undefined) {
      setFocusLocked(true);
    }
  };
  createEffect(() => {
    const root = pageRoot();
    if (!root) return;
    const events = ['pointerdown', 'keydown', 'wheel', 'touchstart'] as const;
    for (const name of events) root.addEventListener(name, noteUserActivity, true);
    // Scroll does not bubble, so it is caught in the capture phase.
    root.addEventListener('scroll', noteUserActivity, true);
    onCleanup(() => {
      for (const name of events) root.removeEventListener(name, noteUserActivity, true);
      root.removeEventListener('scroll', noteUserActivity, true);
    });
  });
  // The page's own state counts as acting too: a pending branch point, a timeline seek, a chosen
  // session. They are set only by the operator (the focus change below clears them).
  createEffect(() => {
    if (pendingBranchPoint() !== null || timelineSeek() !== null || selectedSessionId() !== null) {
      noteUserActivity();
    }
  });
  createEffect(() => {
    const id = standaloneSessionGraphSource();
    if (!id || !clientMounted()) {
      if (browserTaskId() !== graphFor) {
        graphFor = undefined;
        setStandaloneSessionGraph(null);
      }
      return;
    }
    if (id !== graphFor) {
      graphFor = id;
      setStandaloneSessionGraph(null);
      setFocusLocked(false);
    }
    let cancelled = false;
    onCleanup(() => {
      cancelled = true;
    });
    void (async () => {
      let graph: TaskSessionsResponse | null = null;
      try {
        const response = await services.api.listSessions({ perPage: 200 });
        const sessions = buildStandaloneSessionDagFromSessionList({
          routeSessionId: id,
          sessions: response.items,
        });
        if (sessions.length > 0) graph = { task_id: id, sessions, total: sessions.length };
      } catch {
        graph = null;
      }
      if (!cancelled) setStandaloneSessionGraph(prev => graph ?? (graphFor === id ? prev : null));
    })();
  });

  const taskSessionGraph = createMemo(() => {
    const taskSessions = taskSessionsData.latest;
    if ((taskSessions?.sessions?.length ?? 0) > 0) return taskSessions;
    return standaloneSessionGraph() ?? undefined;
  });

  // The route id is the standalone session while the task has no sessions of its own; the list's
  // graph, whenever it arrives, does not change that.
  const standaloneSessionId = createMemo(() => {
    const id = browserTaskId();
    if (!id) return undefined;
    if (taskSessionsResolving()) return undefined;
    const taskSessions = taskSessionsData.latest;
    if ((taskSessions?.sessions?.length ?? 0) > 0) return undefined;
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
        return await services.api.getSession(id);
      } catch {
        return null;
      }
    },
    clientOnlyResourceOptions,
  );

  // The graph that decides which session is focused. The list's graph is left out once the
  // operator has acted before it arrived.
  const focusGraph = createMemo(() => {
    const own = taskSessionsData.latest;
    if ((own?.sessions?.length ?? 0) > 0) return own;
    return focusLocked() ? undefined : (standaloneSessionGraph() ?? undefined);
  });

  const focusedSessionId = createMemo(() => {
    const taskSessions = focusGraph();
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
  const [taskData, { refetch: refetchTask }] = createResource(
    focusedSessionId,
    async (id, { refetching }): Promise<Session | null> => {
      if (!id) return null;
      // The standalone route's own read is reused for the first load only: a
      // refetch (`reconnecting`, below) must read the session again.
      const standaloneSession = standaloneSessionData.latest;
      if (!refetching && standaloneSession?.id === id) return standaloneSession;

      try {
        return await services.api.getSession(id);
      } catch (error) {
        console.error('Failed to load task details:', error);
        return null;
      }
    },
    clientOnlyResourceOptions,
  );
  const task = () => taskData.latest ?? standaloneSessionData.latest;

  // WSID-AREQ1: the handle the server sent on the focused session's record, shown as sent.
  const focusedSessionHandle = createMemo(() => sessionHandleDisplay(task()));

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
      'interrupted',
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
    services.preferences.writeCenterView(next);
  };
  const terminalWsUrl = createMemo(() => {
    // Only build the WS URL when the Terminal view is active — avoids opening a
    // socket for sessions the user never inspects, and keeps the memo inert
    // (and independent of the rest-client method) until then.
    if (!terminalOpened()) return '';
    const sessionId = focusedSessionId();
    if (!sessionId) return '';
    const build = services.api.getSessionTerminalWsUrl?.bind(services.api);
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
  // The upgrade state and `reconnecting` the session list shows
  // (specs/Live-Upgrades.md § Display), read from the focused session as the
  // page last read it (never the previous focus's, which `task()` holds while
  // the next one loads), and dropped once its stream says it ended. The upgrade
  // state changes only when something is installed on the session's machine,
  // so it is shown as of that read; `reconnecting` is expected to clear within
  // seconds, so the session is read again while it shows.
  const upgradeState = createMemo(() => {
    const session = task();
    return session && session.id === focusedSessionId() && !focusedSessionIsTerminal()
      ? sessionUpgradeState(session)
      : null;
  });
  createEffect(() => {
    if (!upgradeState()?.reconnecting) return;
    const timer = setTimeout(() => void refetchTask(), RECONNECTING_RECHECK_MS);
    onCleanup(() => clearTimeout(timer));
  });
  // An ended session has no live terminal: the WebSocket answers 409
  // `no_live_execution` ("use the recording replay endpoints", API.md § "Attach
  // Session Terminal"). Its `/pty` stream replays the recorded terminal and
  // ends, so that is what the panel plays back instead.
  const terminalRecordingUrl = createMemo(() => {
    if (!terminalOpened()) return '';
    const sessionId = focusedSessionId();
    if (!sessionId || !focusedSessionIsTerminal()) return '';
    return sessionPtyUrlFromEventsUrl(services.api.getSessionEventsUrl(sessionId));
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
  // arriving while the user is on the Rich Text view and are ready when they
  // switch to Terminal.
  const [terminalLinkSpans, setTerminalLinkSpans] = createSignal<LinkSpan[]>([]);
  createEffect(() => {
    if (isServer) return;
    const sessionId = liveFocusedSessionId();
    setTerminalLinkSpans([]);
    if (!sessionId) return;
    const unsubscribe = services.events(sessionId, event => {
      if (!isLinkSpansEvent(event) || event.source !== SPAN_TERMINAL) return;
      const spans = normalizeLinkSpans(event.spans);
      if (spans.length === 0) return;
      setTerminalLinkSpans(prev => [...prev, ...spans]);
    });
    onCleanup(unsubscribe);
  });

  // WPAR-AREQ1, WPAR-AREQ2: the cost, spending-rate and context chips of the info row. They
  // are drawn from the session's usage-summary stream (one `summary` frame replaces the
  // whole state; the first arrives on connect), which this page alone opens, closes when the
  // focused session changes or the page goes, and never polls. A finished session gets its
  // final summary and the server's `end`. Only the page on screen holds the stream. The page waits for the session's status like the
  // live-session consumers above, so a missing session opens no stream.
  const statusChipsVm = new StatusChipsVM(services.statusChips);
  const [statusChipsState, setStatusChipsState] = createSignal(statusChipsVm.state);
  const unsubscribeStatusChips = statusChipsVm.subscribe(() =>
    setStatusChipsState(statusChipsVm.state),
  );
  onCleanup(() => {
    unsubscribeStatusChips();
    statusChipsVm.dispose();
  });
  createEffect(() => {
    if (isServer) return;
    const sessionId = focusedSessionId();
    // Only the page on screen holds the stream: a browser keeps six connections per origin over
    // HTTP/1.1 and the warm pages (TDP-AREQ1) would each hold one (WDASH-AREQ1, "Live activity").
    // A page that becomes the shown one connects then, and its first frame arrives at once.
    if (!sessionId || !focusedSessionStatus() || !active()) {
      statusChipsVm.disconnect();
      return;
    }
    statusChipsVm.connect(sessionId);
    onCleanup(() => statusChipsVm.disconnect());
  });
  // WPAR-AREQ2: the context popup's endpoint rows. They are asked when the popup opens and on
  // Refresh, never when a request completes: the stream's frames only tell the VM which main
  // request is the latest, which marks an older answer stale.
  const contextBreakdownVm = new ContextBreakdownVM(services.contextBreakdown);
  const [contextBreakdownView, setContextBreakdownView] = createSignal(contextBreakdownVm.view());
  const unsubscribeContextBreakdown = contextBreakdownVm.subscribe(() =>
    setContextBreakdownView(contextBreakdownVm.view()),
  );
  onCleanup(unsubscribeContextBreakdown);
  createEffect(() => {
    contextBreakdownVm.setSession(focusedSessionId() ?? null);
  });
  createEffect(() => {
    // Read after the session effect above, which clears the latest request of an earlier session.
    focusedSessionId();
    contextBreakdownVm.setLatestRequestId(statusChipsState().summary?.context?.requestId ?? null);
  });
  /** Reads `read` so that the caller re-runs when the VM's state changes. */
  const trackStatusChips =
    <T>(read: () => T): (() => T) =>
    () => {
      statusChipsState();
      return read();
    };
  const statusChips = {
    state: statusChipsState,
    chips: trackStatusChips(() => statusChipsVm.chips),
    costPopup: trackStatusChips(() => statusChipsVm.costPopup),
    contextPopup: trackStatusChips(() => statusChipsVm.contextPopup),
    setShowRealCost: (value: boolean) => statusChipsVm.setShowRealCost(value),
  };
  const contextBreakdown = {
    view: contextBreakdownView,
    open: () => contextBreakdownVm.open(),
    refresh: () => contextBreakdownVm.refresh(),
    tick: () => contextBreakdownVm.tick(),
  };

  // The LLM traffic button's availability check goes through the page's services like every
  // other read, so the fake services answer it and nothing reaches the network (WTA-AREQ5).
  const loadLlmTrafficAvailability = (sessionId: string) =>
    services.api.getLlmTrafficAvailability(sessionId);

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
        return await services.api.listAgentHarborFsBranches({ sessionId });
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
        return await services.api.getSessionTimeline(sessionId);
      } catch {
        return null;
      }
    },
    clientOnlyResourceOptions,
  );

  // Session-Analytics M4: the session's recorded changes (filesystem snapshots)
  // + footprint, backing the header "N changes recorded · S MB" chip and the
  // Snapshot Browser reclamation surface.
  // A relayed panel (PLB-AREQ7): it never holds the page while the machine answers.
  const sessionFsSnapshotsData = createRelayedPanel(
    focusedSessionId,
    sessionId => services.api.listSessionFsSnapshots(sessionId),
    error => relayedPanelErrorText(errorStatus(error), 'Failed to read the recorded changes'),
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

  /**
   * TDP-AREQ7: the activity strip's input, from the recorded timeline. A session
   * runs to now until it ends; with nothing recorded and no span there is no strip.
   */
  const activityStrip = createMemo(() => {
    const timeline = sessionTimelineData.latest;
    if (!timeline) return null;
    const first = timeline.moments[0];
    const last = timeline.moments[timeline.moments.length - 1];
    const startMs = first ? momentMs(first) : Date.now();
    const lastMs = last ? momentMs(last) : startMs;
    return buildActivityStripInput({
      timeline,
      startMs,
      endMs: focusedSessionIsTerminal() ? lastMs : null,
      nowMs: Date.now(),
    });
  });

  // Fetch milestone progress from the REST API
  const [milestoneData] = createResource(
    taskScopedId,
    async id => {
      if (!id) return null;
      try {
        return await services.api.getTaskMilestones(id);
      } catch {
        return null;
      }
    },
    clientOnlyResourceOptions,
  );

  const milestoneProgress = createMemo(() => new MilestoneProgressVM(milestoneData.latest ?? null));

  /**
   * The breadcrumb's progress button ("2/5", the April design): the primary
   * milestone file's completed and total milestones; null without a plan.
   */
  const breadcrumbProgress = createMemo(() => {
    const file = milestoneProgress().files[0];
    if (!file || file.summary.totalMilestones <= 0) return null;
    return {
      completed: file.summary.completedMilestones,
      total: file.summary.totalMilestones,
      percent: file.summary.progressPercent,
      current: milestoneProgress().currentMilestoneLabel,
    };
  });

  /** The plan as the progress viewer draws it (the API sends deliverable counts only). */
  const progressMilestones = createMemo((): Milestone[] => {
    const file = milestoneProgress().files[0];
    if (!file) return [];
    return file.milestones.map(milestone => ({
      id: milestone.id,
      title: milestone.title,
      status: (['planned', 'in_progress', 'completed', 'blocked'].includes(milestone.status)
        ? milestone.status
        : 'planned') as Milestone['status'],
      deliverables: Array.from({ length: milestone.deliverables.total }, (_, index) => ({
        text: `Deliverable ${index + 1} of ${milestone.deliverables.total}`,
        done: index < milestone.deliverables.done,
      })),
    }));
  });
  const [showTaskProgress, setShowTaskProgress] = createSignal(false);

  // Fetch pending feedback from the REST API
  const [feedbackData, { refetch: refetchFeedback }] = createResource(
    taskScopedId,
    async id => {
      if (!id) return null;
      try {
        return await services.api.listFeedback(id, { status: 'pending' });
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
  // The URL's query parameters, read on demand so the sidebar query follows the address bar.
  const searchParams = new Proxy({} as Record<string, string | string[] | undefined>, {
    get: (_target, key) => services.router.searchParams()[key as string],
  });
  const setSearchParams = services.router.setSearchParams;
  // `?at=<ms>`: the LLM traffic page's "Show in session timeline" moment,
  // which the activity timeline focuses (specs/LLM-Traffic-Visualizer.md).
  const timelineFocusMoment = () => {
    const at = searchParams['at'];
    const moment = typeof at === 'string' ? Number(at) : NaN;
    return Number.isFinite(moment) && moment > 0 ? moment : undefined;
  };

  /**
   * The strip's current-position marker: the moment the files show (a seek),
   * else the `?at=` moment the activity timeline focuses.
   */
  const stripViewingMs = createMemo((): number | undefined => {
    const seek = timelineSeek();
    const moment = seek
      ? sessionTimelineData.latest?.moments.find(candidate => candidate.id === seek.momentId)
      : undefined;
    return moment ? momentMs(moment) : timelineFocusMoment();
  });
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
  const unifiedSidebarSessions = () => services.sessionList.state().items;
  const sidebarListStale = createMemo(() => {
    const status = services.sessionList.state().status;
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
      void services.history.facets().then(facets => {
        if (!cancelled) setHistoryFacets(facets);
      });
      onCleanup(() => {
        cancelled = true;
      });
    }),
  );

  // Fetch unified coding + chat sessions for the left sidebar when the settled query changes.
  // Invalid terms are not sent (the parser excludes them), so a typo narrows nothing.
  // The store is app-wide and keeps one query, so only the page on screen reads it: a warm page
  // has no search of its own and would otherwise overwrite the shown page's (TDP-AREQ12).
  let lastHistoryGeneration = historyReadGeneration();
  createEffect(() => {
    if (!clientMounted() || !active()) return;
    const params = historyQueryToRestParams(parsedSidebarQuery(), { limit: 100 });
    // A retry (the generation moved) always reads; showing a page again reuses a list read
    // a minute ago with the same query, so Next costs no history read.
    const generation = historyReadGeneration();
    const forced = generation !== lastHistoryGeneration;
    lastHistoryGeneration = generation;
    let cancelled = false;
    void services.sessionList
      .refresh(params, forced ? {} : { maxAgeMs: SIDEBAR_LIST_MAX_AGE_MS })
      .then(() => {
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
    void services.history.detail(targetId).then(({ detail, stepUp }) => {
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
        // WSID-AREQ1: the row's own record when it carries one, else (for the focused
        // row) the focused session's record.
        const handle =
          sessionHandleDisplay(session) ??
          (session.id === focused ? focusedSessionHandle() : undefined);
        if (handle) {
          item.handle = handle;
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
          return await services.api.diffAgentHarborFsBranch(id);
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

  // The changed files are a relayed panel (PLB-AREQ7): the page does not wait for
  // them, and a machine that does not answer shows "not answering, retry" in the panel.
  const sessionFilesData = createRelayedPanel(
    sessionFileBrowsingTarget,
    target =>
      services.api.listSessionFiles(target.sessionId, {
        page: 1,
        perPage: 100,
        ...(target.snapshotId ? { snapshotId: target.snapshotId } : {}),
      }),
    error =>
      // A fleet session's files are not relayed by this daemon (404): say where they are
      // instead of reporting the missing relay as "Session not found".
      sessionFilesErrorText(errorStatus(error), task()?.labels, () =>
        relayedPanelErrorText(
          errorStatus(error),
          describeApiError(error, 'Failed to inspect session files'),
        ),
      ),
  );
  const sessionFilesError = () => sessionFilesData.error;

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
  /** The session's branch, for the breadcrumb's copy button (the April design). */
  const branchName = createMemo(() => task()?.vcs?.branch ?? null);
  const [branchCopied, setBranchCopied] = createSignal(false);
  const copyBranchName = async () => {
    const branch = branchName();
    if (!branch || typeof navigator === 'undefined' || !navigator.clipboard) return;
    try {
      await navigator.clipboard.writeText(branch);
      setBranchCopied(true);
      setTimeout(() => setBranchCopied(false), 1500);
    } catch {
      // The clipboard refused (no permission): nothing to undo.
    }
  };
  const startingPointSummary = createMemo(() => buildTaskDetailsStartingPointSummary(task()));
  // A session restored by prompt replay (`contextReconstruction: "replay"`,
  // specs/Agent-Time-Travel.md) is marked with the server's warning.
  const contextReconstructionHint = createMemo(() =>
    buildTaskDetailsContextReconstructionHint(task()),
  );
  const [branchMaintenanceStatusData] = createResource(browserTaskId, async id => {
    if (!id) return null;
    try {
      return await services.api.getStartingPointBranchMaintenanceStatus();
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
      return await services.api.getStartingPointImageGcStatus();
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
    services.api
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
    void services.api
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

  const pendingFeedbackCount = createMemo(() => settledList(pendingFeedbackItems).length);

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
    return services.api.reclaimSessionFsSnapshots(sessionId, { snapshotIds });
  };

  const handleFeedbackRespond = async (feedbackId: string, response: unknown) => {
    const id = taskScopedId();
    if (!id) return;
    try {
      await services.api.respondToFeedback(id, feedbackId, { response });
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
        const response = await services.api.branchSessionFromMoment(sessionId, {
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

      const response = await services.api.promptSession(sessionId, text);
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
      const response = await services.api.seekSession(sessionId, {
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

  /**
   * TDP-AREQ7: follows a link of the strip's popup. A recorded moment seeks (read-only);
   * a session opens that session; a commit, summary or question shows the Rich Text view,
   * scrolled to the item when the feed carries an anchor for it.
   */
  const followActivityLink = (link: ActivityLink, event: ActivityEvent) => {
    switch (link.kind) {
      case 'seek':
        void handleScrubberMomentClick(link.momentId);
        break;
      case 'session':
        setSelectedSessionId(link.sessionId);
        break;
      default:
        switchCenterView('activity');
        queueMicrotask(() => scrollToAnchor(pageRoot(), `activity-${event.id}`));
    }
  };

  const handleStopFocusedSession = async () => {
    const sessionId = focusedSessionId();
    if (!sessionId || focusedSessionIsTerminal()) return;

    try {
      await services.api.stopSession(sessionId);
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
      const metadata = await services.api.getSessionFileMetadata(
        sessionId,
        file.path,
        snapshotId ? { snapshotId } : undefined,
      );
      const document = await services.api.readSessionFile(sessionId, file.path, {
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

  /**
   * The Terminal view's download: the terminal's text as plain text, built in
   * the browser from the recording replayed to now (`getTerminalAt`, whose grid
   * is the scrollback then the screen). There is no server-side text export.
   */
  const handleTerminalTextExport = async () => {
    const sessionId = focusedSessionId();
    if (!sessionId || exportingFormat() != null) return;
    setExportingFormat('txt');
    setExportError(null);
    try {
      const moment = await services.api.getTerminalAt(sessionId, Date.now());
      const lines = moment.grid ?? [];
      if (lines.length === 0) throw new Error('The terminal recorded no text');
      const text = terminalTranscriptText(lines);
      triggerConversationDownload(
        new Blob([text], { type: 'text/plain; charset=utf-8' }),
        `session-${sessionId.replace(/[^A-Za-z0-9._-]+/g, '_')}-terminal.txt`,
      );
    } catch (error) {
      setExportError(error instanceof Error ? error.message : 'Export failed');
    } finally {
      setExportingFormat(null);
    }
  };

  const handleConversationExport = async (format: ConversationExportDownloadFormat) => {
    const sessionId = focusedSessionId();
    if (!sessionId || exportingFormat() != null) return;

    setExportingFormat(format);
    setExportError(null);
    try {
      const document = await services.api.exportConversationDocument(sessionId, format);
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
    subscribe: services.events,
  });

  // Manager-follow-up: live agents row + chevron + popup at the breadcrumb tail.
  const managerFollowup = useManagerFollowup({ taskId: taskScopedId, api: services.api });

  // Sudo-broker approval (M5 auto-mount): polls the focused session's pending
  // privileged-command requests and surfaces the `SudoApprovalCard` whenever one
  // is live, removing it once every request is resolved.
  const sudoApprovals = useSudoApprovals({ sessionId: liveFocusedSessionId, api: services.api });

  // Egress (domain) broker approval (EG1 auto-mount): polls the focused
  // session's pending network-access requests and surfaces the
  // `DomainApprovalCard` whenever one is live, removing it once every request is
  // resolved. The analog of the sudo auto-mount above.
  const domainApprovals = useDomainApprovals({
    sessionId: liveFocusedSessionId,
    api: services.api,
  });

  // Moderated-driving suggestions (Session-Sharing M9 auto-mount): polls the
  // focused session's pending suggest-and-approve queue and surfaces the
  // `SuggestionCard` approver surface (inline approve / edit-and-approve /
  // dismiss) whenever a suggest-mode participant proposes a message, removing it
  // once every proposal is resolved. `suggestions.pendingCount()` feeds the
  // pending-proposal count indicator.
  const suggestions = useSuggestions({ sessionId: liveFocusedSessionId, api: services.api });

  // Interactive login request (M3 auto-mount): polls the durable login-request
  // stream and surfaces the blocked-bucket `LoginRequiredCard` — sorted ahead of
  // async feedback — whenever a `LoginRequest` for this task is pending, keeping
  // a just-completed request visible long enough to render its ✓ success state
  // in place. Cancelling withdraws the request (tearing down the surface).
  const loginRequests = useLoginRequests({ taskId: taskScopedId, api: services.api });

  // Approval requests (APR-AREQ2): the step an agent wants a person to approve
  // (an `approval_request` inbox item). Surfaces the `ApprovalRequestCard` with
  // the step's exact content, evidence, expiry and required category, and the
  // approve / edit-and-approve / reject actions, while one is pending for this
  // task or its focused session.
  const approvalRequests = useApprovalRequests({
    taskId: taskScopedId,
    sessionId: liveFocusedSessionId,
    api: services.api,
  });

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
      if (!active()) return;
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
  useTokenUsage(liveFocusedSessionId, { subscribe: services.events });

  // Context files tracking from ContextFiles SSE events.
  // Subscribes to the same focused leaf session's SSE stream (deduplicated by SSE manager)
  // and maintains a ContextFilesVM for the sidebar panel.
  const contextFilesResult = useContextFiles(liveFocusedSessionId, { subscribe: services.events });
  const contextFilesGrouped = createMemo(() => {
    contextFilesResult.updateTrigger();
    return contextFilesResult.contextFiles().grouped;
  });
  const contextFilesTotalCount = createMemo(() => {
    contextFilesResult.updateTrigger();
    return contextFilesResult.contextFiles().totalCount;
  });

  // The page has one breadcrumb, the one its header renders (TDP-AREQ2). The
  // global navbar and its `workspace / task` trail are not shown on this route,
  // so nothing is written to the shared breadcrumb context.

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
    if (hasLiveFiles() || settledList(filteredModifiedFiles).length > 0) return null;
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
    // Inside this page only: warm pages (TDP-AREQ1) can show the same file.
    scrollToAnchor(pageRoot(), anchorId);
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
    api: services.api,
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
    directory: () => services.terminalLinkDirectory.current(),
    refreshDirectory: () => services.terminalLinkDirectory.refresh(),
    ...terminalLinkLookups(services.api),
  });
  // A file followed from the terminal opens the files sidebar, which the viewer
  // may have closed (TLINK-AREQ3). The view switch itself never closes it (TDP-AREQ16).
  const handleOpenTerminalFileLink = (target: LinkTarget) => {
    setFilesVisible(true);
    handleOpenFileLink(target);
  };
  // A session followed from the terminal switches the page by a client-side
  // route change (TLINK-AREQ3, TDP-AREQ14). Warming it on hover is the
  // TDP-AREQ1 warm-item cache's job once it exists.
  const handleOpenTerminalSession = (id: string) =>
    navigate(withSidebarQuery(`/tasks/${encodeURIComponent(id)}`));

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
      if (!active()) return;
      // An Esc already handled (a popup closing) is not a request to leave.
      if (event.key === 'Escape' && !event.defaultPrevented) {
        event.preventDefault();
        navigate('/');
      }
    };

    window.addEventListener('keydown', handleKeyDown);
    onCleanup(() => window.removeEventListener('keydown', handleKeyDown));
  });
  /** Answers an agent question (the View passes it to the activity timeline). */
  const answerQuestion = (
    session: string,
    request: string,
    answer: Parameters<typeof services.api.answerQuestion>[2],
  ) => services.api.answerQuestion(session, request, answer);

  return {
    answerQuestion,
    menuSections,
    /** The breadcrumb's workspace switcher (its list and template picker). */
    workspaceSwitcher: services.workspaceSwitcher,
    api: services.api,
    events: services.events,
    activeChatSession,
    branchOptions,
    capabilities,
    centerView,
    clientMounted,
    contextFilesGrouped,
    contextFilesTotalCount,
    contextReconstructionHint,
    displayedDiffSummary,
    domainApprovals,
    exportError,
    exportingFormat,
    filePreviews,
    filteredCodingTaskHistoryItems,
    filteredModifiedFiles,
    focusedAgentLabel,
    focusedSessionId,
    focusedSessionIsTerminal,
    focusedSessionStatus,
    focusedTaskSession,
    focusedSessionHandle,
    getDiffForFile,
    getDiffStateForFile,
    handleBranchSelection,
    handleConversationExport,
    handleFeedbackRespond,
    handleFileClick,
    handleHealthChipActivate,
    handleLoadFullFile,
    handleNavigateToFile,
    handleOpenFileLink,
    handleOpenTerminalFileLink,
    handleOpenTerminalSession,
    terminalLinkResolver,
    handleReclaimSnapshots,
    activityStrip,
    followActivityLink,
    handleScrubberBranch,
    handleScrubberMomentClick,
    handleSessionSelection,
    handleStopFocusedSession,
    active,
    handleSubmitPrompt,
    handleTimelineBranch,
    healthChips,
    historyFacets,
    historySignInRequired,
    historyStepUp,
    initialActivityEvents,
    initialActivityEventsOwnerSessionId,
    isFilesVisible,
    isTaskListVisible,
    approvalRequests,
    loginRequests,
    managerFollowup,
    milestoneData,
    milestoneProgress,
    modifiedFilesEmptyState,
    navigate,
    openedReadonlyFile,
    pendingBranchPoint,
    pendingFeedbackCount,
    pendingFeedbackItems,
    promptSubmissionState,
    recordedChanges,
    refetchSessionFsSnapshots: sessionFsSnapshotsData.refetch,
    requestSessionFileDiff,
    scrubberTimeline,
    searchQuery,
    selectedBranchId,
    selectedChatSessionId,
    semanticIndexStatus,
    sessionFileBrowsingAvailable,
    sessionFilesComparisonNote,
    sessionFootprint,
    sessionGraph,
    sessionInfos,
    sessionOptions,
    sessionTimelineData,
    setFilesVisible,
    /** The sidebar at the full width, if one is; the right one is the Files view. */
    expandedSidebar,
    setExpandedSidebar,
    toggleFilesFullWidth,
    filesListPinned: options.filesListPinned ?? false,
    setFootprintOverride,
    setHistoryReadGeneration,
    setHistoryStepUp,
    setOpenedReadonlyFile,
    setRecordingHadNoTerminal,
    setSearchQuery,
    setSelectedChatSessionId,
    setShowFeedbackPanel,
    setShowSemanticSearch,
    setShowSnapshotBrowser,
    setSidebarSearchQuery,
    setStatusFilter,
    setStreamTerminalSessionId,
    setTaskListVisible,
    setTerminalGrid,
    setTerminalWatchOnly,
    sharingPolicy,
    showFeedbackPanel,
    showSemanticSearch,
    showSnapshotBrowser,
    sidebarChatHistoryItems,
    sidebarListStale,
    sidebarSearchQuery,
    startingPointImageGcStatus,
    startingPointMaintenanceStatus,
    startingPointSummary,
    statusChips,
    contextBreakdown,
    statusFilter,
    sudoApprovals,
    suggestions,
    switchCenterView,
    centerViewChoice,
    task,
    taskDetailsLayout,
    taskDetailsResolving,
    taskId,
    terminalEnded,
    terminalGrid,
    terminalLinkSpans,
    terminalOpened,
    terminalReadOnly,
    terminalViewerSize,
    setTerminalViewerSize,
    setPageRoot,
    loadLlmTrafficAvailability,
    terminalRecordingUrl,
    terminalViewLayout,
    terminalWatchOnly,
    terminalWsUrl,
    timelineBusyMoment,
    timelineFocusMoment,
    timelineSeek,
    upgradeState,
    workspaceName,
    workspacePath,
    branchName,
    branchCopied,
    copyBranchName,
    breadcrumbProgress,
    progressMilestones,
    showTaskProgress,
    setShowTaskProgress,
    handleTerminalTextExport,
    stripViewingMs,
  };
}

/** What the page downloads: a conversation export, or the terminal's text. */
export type PageExportFormat = ConversationExportDownloadFormat | 'txt';

/** The terminal's lines as a text file: trailing blanks trimmed, one newline at the end. */
export function terminalTranscriptText(lines: readonly string[]): string {
  const trimmed = lines.map(line => line.replace(/\s+$/, ''));
  while (trimmed.length > 0 && trimmed[trimmed.length - 1] === '') trimmed.pop();
  return `${trimmed.join('\n')}\n`;
}

export type TaskDetailsPageVM = ReturnType<typeof createTaskDetailsPageVM>;
