/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task details page ViewModel (specs/WebUI-Testing-Architecture.md,
 * WTA-AREQ3 and WTA-AREQ8). It holds the page's state, derived values and
 * actions; `TaskDetailsPageView` renders from it and nothing else. Extracted
 * mechanically from the route component so behaviour is unchanged.
 */

import type { ModelEntry } from '@agent-harbor/webui-shared/components/common/ModelsDropdown';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { attachmentsNote, createComposerAttachments } from './composer-attachments';
import { agentDisplayName, agentModelId } from '../../viewmodel/agent-display-name';
import type { StepUpRequirement } from '../../lib/data-access';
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
import { isServer } from 'solid-js/web';
import {
  createModelSwitchVM,
  spendByModelFromSummary,
  type ModelSwitchVMOptions,
} from './session-models';
import {
  createSessionsSearchSource,
  type SearchSource,
} from '@agent-harbor/webui-shared/lib/session-search-results';
import { isTerminalStatus } from '@agent-harbor/sse-client';
import { normalizeLinkSpans, normalizeLinkTarget } from '@agent-harbor/webui-shared/lib/linkify';
import { sessionHandleDisplay } from '@agent-harbor/webui-shared/lib/session-handle';
import { StatusChipsVM } from '@agent-harbor/webui-shared/viewmodel/status-chips-vm';
import { AutocompleteVM } from '@agent-harbor/webui-shared/viewmodel/autocomplete-vm';
import { ContextBreakdownVM } from '@agent-harbor/webui-shared/viewmodel/context-breakdown-vm';
import {
  ACCOUNT_REFRESH_INTERVAL_MS,
  AccountPopupVM,
} from '@agent-harbor/webui-shared/viewmodel/account-popup-vm';
import {
  SPAN_TERMINAL,
  type LinkSpan,
  type LinkTarget,
} from '@agent-harbor/webui-shared/lib/hit-test';
import {
  ApiClientError,
  isIdentifierSpansEvent,
  isLinkSpansEvent,
} from '@agent-harbor/rest-client';
import type { TerminalTextSpan } from '@agent-harbor/webui-shared/lib/terminal-links';
import type {
  BranchMaintenanceStatusResponse,
  ExecutionContractRecord,
  PreventedHaltLeafTable,
  StartingPointImageGcStatusResponse,
} from '@agent-harbor/rest-client';
import type { ModifiedFile } from '@agent-harbor/webui-shared/components/task-details/file-types';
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
import { type FilePreviewState } from '@agent-harbor/webui-shared/components/task-details/FileDiff';
import { sharingPolicyFromCapabilities } from '@agent-harbor/webui-shared/components/task-details/ShareControl';
import {
  deriveTaskHealthChips,
  readPreventedHaltsLeaves,
  readPreventedHaltsPublication,
  type HealthChipNavIntent,
} from '@agent-harbor/webui-shared/viewmodel/task-health-chips-vm';
import type { PublishedLeaf } from '@agent-harbor/webui-shared/viewmodel/halts-popup-vm';
import { useModifiedFiles } from '../../hooks/useModifiedFiles';
import { useContextFiles } from '../../hooks/useContextFiles';
import { useTokenUsage } from '../../hooks/useTokenUsage';
import { useManagerFollowup } from '../../hooks/useManagerFollowup';
import { useInbox } from '../../contexts/InboxContext';
import { createReframedQuestionState } from './reframed-question-state';
import {
  fileInspectionEmptyState,
  sessionFilesErrorText,
} from '../../lib/session-inspection-errors';
import { timelineMomentsToSessionEvents } from '../../lib/session-timeline-events';
import {
  createKeyframeClient,
  keyframesUrlFromEventsUrl,
  restKeyframesAt,
  type FetchKeyframes,
} from '@agent-harbor/webui-shared/lib/terminal-keyframes';
import {
  readScrubSetting,
  readSidebarSetting,
  saveScrubSetting,
  saveSidebarSetting,
  type ScrubMode,
} from '@agent-harbor/webui-shared/lib/ui-settings';
import {
  createShownSidebars,
  createSidebarPreference,
} from '@agent-harbor/webui-shared/lib/sidebar-preference';
import { sidebarsStartHidden } from '@agent-harbor/webui-shared/lib/shell-layout';
import { useSudoApprovals } from '../../hooks/useSudoApprovals';
import { useDomainApprovals } from '../../hooks/useDomainApprovals';
import { useSuggestions } from '../../hooks/useSuggestions';
import { useApprovalRequests } from '../../hooks/useApprovalRequests';
import { useLoginRequests } from '../../hooks/useLoginRequests';
import type { StatusFilter } from '@agent-harbor/webui-shared/viewmodel/modified-files-vm';
import { TaskDetailsLayoutVM } from '@agent-harbor/webui-shared/viewmodel/task-details-layout-vm';
import { centerViewFor, sessionHasTerminal, type CenterView } from '../../viewmodel/center-view-vm';
import { createApiLlmTrafficServices } from '../../components/llm-traffic/llm-traffic-services';
import type { TrafficStateStore } from '../../viewmodel/llm-traffic-page-vm';
import { createSessionViewModels } from './session-view-models';
import type { DiffSummaryStats } from '@agent-harbor/webui-shared/viewmodel/task-diff-summary-vm';
import { MilestoneProgressVM } from '@agent-harbor/webui-shared/viewmodel/milestone-progress-vm';
import {
  progressFraction,
  progressText,
  type Milestone,
} from '@agent-harbor/webui-shared/viewmodel/milestone-vm';
import type { SessionTimeline as ScrubberTimeline } from '@agent-harbor/webui-shared/viewmodel/timeline-vm';
import type {
  FeedbackResponseItem,
  ConversationExportDownloadFormat,
  AgentHarborFsBranchInfo,
  AgentHarborFsBranchDiffResponse,
  SessionDiffResponse,
  SessionFileMetadata,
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
import type { SessionInfo } from '@agent-harbor/webui-shared/viewmodel/session-breadcrumbs-vm';
import { buildSessionGraph } from '@agent-harbor/webui-shared/viewmodel/session-breadcrumbs-vm';
import { forkName } from '../../viewmodel/fork-title';
import {
  buildStandaloneSessionDagFromSessionList,
  resolveSelectedLeafSessionId,
} from '@agent-harbor/webui-shared/viewmodel/task-details-session-resolution-vm';
import { buildTaskDetailsContextReconstructionHint } from '@agent-harbor/webui-shared/viewmodel/task-details-context-reconstruction-vm';
import { buildTaskDetailsStartingPointSummary } from '@agent-harbor/webui-shared/viewmodel/task-details-starting-point-summary-vm';
import { buildTaskDetailsStartingPointMaintenanceStatus } from '@agent-harbor/webui-shared/viewmodel/task-details-starting-point-maintenance-vm';
import { buildTaskDetailsStartingPointImageGcStatus } from '@agent-harbor/webui-shared/viewmodel/task-details-starting-point-image-gc-vm';
import { buildStartingPointEvent } from '@agent-harbor/webui-shared/viewmodel/task-details-starting-point-event-vm';
import { buildContractionPanel } from '@agent-harbor/webui-shared/viewmodel/task-details-contraction-vm';
import { sessionUpgradeState } from '@agent-harbor/webui-shared/viewmodel/session-upgrade-state-vm';
import {
  isSessionlessTask,
  isTaskDetailsRouteResolving,
  resolveTaskScopedRouteId,
} from '../../viewmodel/task-details-task-scope-vm';
import {
  getRepoName,
  promptDisplayTitle,
} from '@agent-harbor/webui-shared/viewmodel/session-card-vm';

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

function taskSessionRoleTitle(role: string | null | undefined, index: number): string {
  switch (role) {
    case 'startup':
      return format(t`Startup session`);
    case 'implementation':
      return format(t`Implementation session`);
    case 'continuation':
      return format(t`Continuation session`);
    default: {
      if (role) return role;
      const number = index + 1;
      return format(
        t({
          comment: "A task's session with no role, by its position (1, 2, …)",
        })`Session ${number}`,
      );
    }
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
import type {
  ActivityEvent,
  ActivityLink,
} from '@agent-harbor/webui-shared/viewmodel/activity-strip-vm';
import type { ChatHistorySessionDetailDto } from './history-types';
import { chatHistoryTurns } from './chat-history-turns';
import { createWorkspaceSidebarVM } from '../../components/sidebar/workspace-sidebar-vm';
import type { TaskDetailsServices } from './services';
import type { SidebarTabId } from '../../components/changes-sidebar/changes-vm';

/** What makes two terminal marks placed by their line text the same mark. */
function textSpanKey(span: TerminalTextSpan): string {
  return `${span.lineText}\u0000${span.start}\u0000${span.end}\u0000${span.targets[0]?.path ?? ''}`;
}

/**
 * What the viewer chose, which holds for every task page (TDP-AREQ1: a warm page must
 * look the way the page they leave does): the Activity or Terminal view they picked and
 * whether the sessions sidebar is open. Pages kept side by side share one of these.
 */
import type { TaskPagePanel } from './task-page-panel';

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
  taskListVisible?: boolean,
  storage?: SidebarStateStorage | undefined,
): TaskDetailsViewerState {
  return {
    centerViewChoice: createSignal<CenterView | null>(services.preferences.readCenterView()),
    // As the user keeps it on every page (TOP-66, `ui.sidebar.left`).
    taskListVisible: createSidebarPreference('left', taskListVisible),
    sidebars: createSidebarStateStore(storage),
  };
}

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
  /** Whether the Code category's file list opens pinned beside the diff. */
  filesListPinned?: boolean;
  /** The right sidebar's category to open on instead of what needs the operator (a story's). */
  reviewTab?: SidebarTabId;
  /** The top bar pie's popup (the milestones and the sessions) opens with the page (a story's). */
  progressOpen?: boolean;
  /** The feedback request whose form opens with the page (a story's). */
  openFeedbackId?: string;
  /**
   * The questions a Manager's fork is composing a reframed question for, by
   * question id, with that fork's session id (its Stop stops it). Stand-in
   * only: the API carries no such state yet (TDP-AREQ26 "Composing"), so only
   * stories and tests set it.
   */
  managerComposing?: Readonly<Record<string, string>>;
  /**
   * The Manager's proposed answers (**Send draft**), by question id. Stand-in
   * only: the API carries no draft yet (FM-AREQ55 "Pass on"), so only stories
   * and tests set it.
   */
  managerProposals?: Readonly<Record<string, unknown>>;
  /** The model dialog opens with the page, at a step (a story's). */
  modelDialog?: ModelSwitchVMOptions;
  /** The centre group's spend or context popup opens with the page (a story's). */
  usagePopup?: TaskPagePanel;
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
  /**
   * The open feedback request whose form is open above the instructions card
   * (the operator, 2026-11-19: the changes sidebar's "Needs you" strip gives
   * way to rows in the centre column); null: none.
   */
  const [openFeedbackId, setOpenFeedbackId] = createSignal<string | null>(
    options.openFeedbackId ?? null,
  );
  /** The questions a Manager's fork composes a reframed question for: question id → fork. */
  const [managerComposing, setManagerComposing] = createSignal<Readonly<Record<string, string>>>(
    options.managerComposing ?? {},
  );
  const managerProposal = (questionId: string): unknown => options.managerProposals?.[questionId];
  /**
   * Stops the Manager's fork composing a reframed question for `questionId`
   * (FM-AREQ55: the operator always sees the Manager at work and can act
   * first): the fork's session is stopped, and the row stops saying so.
   */
  const stopManagerComposing = async (questionId: string) => {
    const fork = managerComposing()[questionId];
    if (!fork) return;
    try {
      await services.api.stopSession(fork);
      setManagerComposing(({ [questionId]: _stopped, ...rest }) => rest);
    } catch (error) {
      console.error('Failed to stop the Manager composing:', error);
    }
  };
  /** The composer's attachments: picked files and recorded voice clips. */
  const composer = createComposerAttachments(services.voice);
  /**
   * The agents the composer's messages go to, chosen in the spend popup (the
   * operator, 2026-11-19: "The choice of agents is nested inside the popup menu
   * for the money spend").
   */
  const [composerModels, setComposerModels] = createSignal<ModelEntry[]>([]);
  const [wantTaskList, setWantTaskList] =
    options.viewer?.taskListVisible ?? createSidebarPreference('left', options.taskListVisible);
  // The files sidebar is per session and lives in the store the viewer owns, above
  // the page (PLB-AREQ8): a remount or a task switch keeps it. The page option is
  // only the answer for a session the store has never seen.
  const sidebars: SidebarStateStore = options.viewer?.sidebars ?? createSidebarStateStore();
  const sidebarSessionKey = (): string => focusedSessionId() ?? browserTaskId() ?? '';
  // Before the page knows its session (the id resolves after mount) a toggle is
  // still the viewer's: it is kept here and carried over once there is a key.
  const [unkeyedFilesVisible, setUnkeyedFilesVisible] = createSignal<boolean | undefined>();
  const filesStart = options.filesVisible;
  const wantFiles = (): boolean => {
    const stored = sidebars.entries()[sidebarSessionKey()];
    // A session the store has never seen: the user's choice on every page
    // (TOP-66, `ui.sidebar.right`).
    return stored
      ? stored.filesVisible
      : (unkeyedFilesVisible() ?? filesStart ?? readSidebarSetting('right'));
  };
  const setWantFiles = (value: boolean): void => {
    const key = sidebarSessionKey();
    if (key) sidebars.update(key, { filesVisible: value });
    else setUnkeyedFilesVisible(value);
    saveSidebarSetting('right', value);
  };
  // What shows: the user's choices, unless the width hid a sidebar. A window
  // too narrow for both sidebars opens the page alone (read once: on every
  // call it would follow the window's width behind the shell's back), and the
  // shell's width hides change nothing the user chose; widening shows the
  // sidebars again (shell-layout.ts, WUI-SH-12).
  const shownSidebars = createShownSidebars(
    [wantTaskList, setWantTaskList],
    [wantFiles, setWantFiles],
    options.taskListVisible === undefined &&
      options.filesVisible === undefined &&
      sidebarsStartHidden(),
  );
  const isTaskListVisible = shownSidebars.left.shown;
  const setTaskListVisible = shownSidebars.left.set;
  const isFilesVisible = shownSidebars.right.shown;
  const setFilesVisible = shownSidebars.right.set;
  // The sidebar widened to the full width (the shell's resizable mode, as on the
  // home page): the Files view's diff then reflows to the page's width.
  const [expandedSidebar, setExpandedSidebar] = createSignal<'left' | 'right' | null>(
    options.expanded ?? null,
  );
  const [promptSubmissionState, setPromptSubmissionState] = createSignal<
    'idle' | 'submitting' | 'unconfirmed' | 'confirmed'
  >('idle');
  const [exportingFormat, setExportingFormat] = createSignal<PageExportFormat | null>(null);
  const [exportError, setExportError] = createSignal<string | null>(null);
  const [selectedSessionId, setSelectedSessionId] = createSignal<string | null>(null);
  const [streamTerminalSessionId, setStreamTerminalSessionId] = createSignal<string | null>(null);
  const [selectedBranchId, setSelectedBranchId] = createSignal<string | null>(null);
  // The pending fork (TDP-AREQ7): ONE at a time. Choosing another point moves
  // it; sending forks from it; cancelling (the feed's marker, the composer's
  // label or Esc in the composer) drops it. `cardId` is the feed card the fork
  // follows: the feed shows its marker after that card and dims what follows.
  const [pendingBranchPoint, setPendingBranchPoint] = createSignal<{
    position: number;
    momentId: string;
    cardId?: string;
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
  // visibility swap and the xterm instance and its socket survive. Each
  // session's terminal is its own (`sessionViews`, below).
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

  // A task with no session yet (TDP-AREQ22, "A request with no session"): its page
  // shows the task's open questions and an empty feed.
  const sessionlessTask = createMemo(() =>
    isSessionlessTask({
      routeId: browserTaskId(),
      taskSessions: taskSessionsData.latest,
      taskSessionsLoading: taskSessionsResolving(),
      standaloneSession: standaloneSessionData.latest,
      standaloneSessionLoading: standaloneSessionData.loading,
    }),
  );

  // The task-scoped reads (its questions, milestones, …) run for a task with
  // sessions and for one with none; never for a standalone session's id.
  const taskScopedId = createMemo(() =>
    sessionlessTask()
      ? browserTaskId()
      : resolveTaskScopedRouteId({
          routeId: taskId(),
          taskSessions: taskSessionsData.latest,
          taskSessionsLoading: taskSessionsResolving(),
        }),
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
  // Each session's value is its model's (`sessionViews`); this is the choice
  // a newly focused session starts with: the last one made for a focused
  // session, off at first.
  const [focusedWatchOnlyChoice, setFocusedWatchOnlyChoice] = createSignal(false);
  // A session whose work ended has no live agent, so its terminal must be
  // read-only: opening an interactive socket to it addresses a process that is
  // gone. The focused session's status as its detail was last read, against
  // the one list of ended statuses (`sse-client`'s `isTerminalStatus`).
  const focusedSessionEnded = createMemo(() =>
    isTerminalStatus(String((task() as { status?: unknown } | null | undefined)?.status ?? '')),
  );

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
    // LTV-AREQ7: LLM is kept in the URL (`?view=raw-llm&x=…&llmq=…`).
    const inUrl = services.router.searchParams()['view'];
    if ((next === 'raw-llm') !== (inUrl === 'raw-llm')) {
      services.router.setSearchParams(
        { view: next === 'raw-llm' ? 'raw-llm' : undefined },
        { replace: true },
      );
    }
  };
  // A link to LLM (`?view=raw-llm`) opens it, whatever the viewer chose last.
  if (services.router.searchParams()['view'] === 'raw-llm') setCenterViewChoice('raw-llm');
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
  //
  // The stage writes a terminal batch with file marks twice under one
  // timestamp: as `LinkSpans` (placed by `anchor_byte` or `line`) and as
  // `IdentifierSpans` (placed by the line's text). A program that scrolls by
  // region or redraws in place (an agent's TUI) puts a line where neither the
  // anchor nor the line index names it on this terminal, so a batch that has
  // an `IdentifierSpans` twin is placed by its text and its `LinkSpans` is
  // dropped (specs/Clickable-Identifiers.md, "Source-map format").
  const [terminalLinkBatches, setTerminalLinkBatches] = createSignal<
    Array<{ timestamp: string; spans: LinkSpan[] }>
  >([]);
  const [terminalTextSpans, setTerminalTextSpans] = createSignal<TerminalTextSpan[]>([]);
  const [terminalTextBatchTimestamps, setTerminalTextBatchTimestamps] = createSignal<string[]>([]);
  const terminalLinkSpans = createMemo<LinkSpan[]>(() => {
    const twinned = new Set(terminalTextBatchTimestamps());
    return terminalLinkBatches()
      .filter(batch => !twinned.has(batch.timestamp))
      .flatMap(batch => batch.spans);
  });
  createEffect(() => {
    if (isServer) return;
    const sessionId = liveFocusedSessionId();
    setTerminalLinkBatches([]);
    setTerminalTextSpans([]);
    setTerminalTextBatchTimestamps([]);
    if (!sessionId) return;
    const unsubscribe = services.events(sessionId, event => {
      if (isLinkSpansEvent(event) && event.source === SPAN_TERMINAL) {
        const spans = normalizeLinkSpans(event.spans);
        if (spans.length === 0) return;
        setTerminalLinkBatches(prev => [...prev, { timestamp: String(event.timestamp), spans }]);
      } else if (isIdentifierSpansEvent(event) && event.source === SPAN_TERMINAL) {
        const lineText = event.line_text ?? '';
        const placed: TerminalTextSpan[] = [];
        for (const span of event.spans) {
          // The terminal panel acts on file marks; other kinds are placed
          // by the milestones that give them an action.
          if (span.id_kind !== 'file' || lineText === '') continue;
          placed.push({
            lineText,
            start: span.start,
            end: span.end,
            targets: span.targets.map(normalizeLinkTarget),
          });
        }
        setTerminalTextBatchTimestamps(prev => [...prev, String(event.timestamp)]);
        if (placed.length === 0) return;
        // A line the stage marks again after it changed repeats its marks.
        setTerminalTextSpans(prev => {
          const seen = new Set(prev.map(textSpanKey));
          return [...prev, ...placed.filter(span => !seen.has(textSpanKey(span)))];
        });
      }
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

  // WPAR-AREQ3, WPAR-AREQ4: the runway chip, the account popup and Switch Account. The session's
  // account is the one its latest `llm_usage` record names (the page's own event subscription,
  // below); the chip and the popup show what `GET /api/v1/account-limits` and
  // `GET /api/v1/account-picker` serve for it, read when the account is known, when the popup
  // opens, after a switch, and every ACCOUNT_REFRESH_INTERVAL_MS (SVSB § Runway) while the page is
  // on screen: the page holds no runway or rate rule of its own. Without the `account` service
  // there is no chip.
  const accountPopupVm = services.account
    ? new AccountPopupVM(services.account, {
        // The confirmation states the breakdown's cost if cold: opening the picker asks for it
        // (a breakdown already held is not asked again).
        coldCost: () => contextBreakdownVm.coldCost(),
        ask: () => contextBreakdownVm.open(),
      })
    : null;
  const [accountVersion, setAccountVersion] = createSignal(0);
  if (accountPopupVm) {
    const unsubscribeAccount = accountPopupVm.subscribe(() => setAccountVersion(v => v + 1));
    onCleanup(unsubscribeAccount);
    createEffect(() => {
      accountPopupVm.setSession(focusedSessionId() ?? null);
    });
    // The confirmation's cost line follows the breakdown as it is counted.
    createEffect(() => {
      contextBreakdownView();
      accountPopupVm.costChanged();
    });
    // The account of the session's latest request: from the same multiplexed event subscription
    // the activity timeline uses, so it adds no connection.
    createEffect(() => {
      if (isServer) return;
      const sessionId = liveFocusedSessionId();
      if (!sessionId) return;
      // The recent events are replayed to a subscriber that joins a connection the activity
      // timeline already holds, so the account is known whichever subscribed first.
      const unsubscribe = services.events(
        sessionId,
        event => {
          if (event.type === 'llm_usage') accountPopupVm.observe(event);
        },
        { replayRecentEvents: true },
      );
      onCleanup(unsubscribe);
    });
    // The limits are read again at the interval the status row states, while this page is the
    // one on screen; the chip's countdown is redrawn from the viewer's clock at each tick.
    createEffect(() => {
      if (isServer || !active() || !liveFocusedSessionId()) return;
      const timer = setInterval(() => accountPopupVm.refresh(), ACCOUNT_REFRESH_INTERVAL_MS);
      onCleanup(() => clearInterval(timer));
    });
  }
  /** Reads `read` so that the caller re-runs when the account VM's state changes. */
  const trackAccount =
    <T>(read: (vm: AccountPopupVM) => T): (() => T | undefined) =>
    () => {
      accountVersion();
      return accountPopupVm ? read(accountPopupVm) : undefined;
    };
  const accountPopup = {
    /** Whether the page has the account service at all. */
    available: accountPopupVm !== null,
    segment: trackAccount(vm => vm.segment()),
    rows: trackAccount(vm => vm.rows()),
    costRows: trackAccount(vm => vm.costRows()),
    button: trackAccount(vm => vm.switchButton()),
    notes: trackAccount(vm => vm.notes()),
    picker: trackAccount(vm => vm.switchPicker),
    open: () => accountPopupVm?.open(),
    beginSwitch: () => void accountPopupVm?.beginSwitch(),
  };

  // The LLM traffic: the view switch's availability check and the LLM view
  // (TDP-AREQ24) go through the page's services like every other read, so the
  // fake services answer them and nothing reaches the network (WTA-AREQ5).
  const llmTraffic = services.llmTraffic ?? createApiLlmTrafficServices(services.api);
  const loadLlmTrafficAvailability = (sessionId: string) =>
    llmTraffic.getLlmTrafficAvailability(sessionId);
  // Read the first time LLM is shown, then kept for the session while the
  // viewer switches views (each session's own: `sessionViews`, below).
  // The LLM view's query and exchange live in the page URL (LTV-AREQ7):
  // `?x=<exchange>&llmq=<query>` (`q` is the history sidebar's).
  const urlParam = (key: string): string => {
    const value = services.router.searchParams()[key];
    return typeof value === 'string' ? value : Array.isArray(value) ? (value[0] ?? '') : '';
  };
  const rawLlmState: TrafficStateStore = {
    read: () => ({ query: urlParam('llmq'), selected: urlParam('x') || undefined }),
    write: (next, options) =>
      services.router.setSearchParams(
        { llmq: next.query.trim() || undefined, x: next.selected },
        { replace: options?.replace ?? false },
      ),
  };

  const taskDetailsResolving = createMemo(() =>
    isTaskDetailsRouteResolving({
      hasResolvedTask: task() != null || sessionlessTask(),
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

  // ── Each session's terminal and LLM traffic (TDP-AREQ11, TDP-AREQ26) ──
  // The page's session set: the focused session, and the Manager's fork while
  // its reframed question is shown (its transcript is in the column while the
  // asker's viewer is in the form). The Manager's session is bound once the
  // reframed question's state exists, further down.
  const [managerViewSession, bindManagerViewSession] = createSignal<Accessor<string | undefined>>(
    () => undefined,
  );
  const statusOfSession = (sessionId: string): string | undefined =>
    sessionOptions().find(session => session.id === sessionId)?.status;
  const sessionViews = createSessionViewModels({
    sessionIds: () => [focusedSessionId(), managerViewSession()()],
    // "No live agent" and "its terminal is the recording" read the same
    // status list; they differ only for the focused session, whose event
    // stream may say it ended before its status does.
    ended: sessionId =>
      sessionId === focusedSessionId()
        ? focusedSessionEnded()
        : isTerminalStatus(statusOfSession(sessionId) ?? ''),
    recorded: sessionId =>
      sessionId === focusedSessionId()
        ? focusedSessionIsTerminal()
        : isTerminalStatus(statusOfSession(sessionId) ?? ''),
    // The Manager's terminal starts interactive, like every other terminal
    // (operator, 2026-12-02, ah-manager-questions q5); its watch-only box is
    // its own from then on. A focused session starts with the last choice
    // made for one.
    watchOnlyDefault: sessionId =>
      sessionId === managerViewSession()() ? false : focusedWatchOnlyChoice(),
    terminalWsUrl: (sessionId, options) => {
      const build = services.api.getSessionTerminalWsUrl?.bind(services.api);
      return build ? build(sessionId, options) : '';
    },
    recordingUrl: sessionId =>
      sessionPtyUrlFromEventsUrl(services.api.getSessionEventsUrl(sessionId)),
    llmTraffic,
    // The focused session's LLM query and exchange are the page URL's
    // (LTV-AREQ7); another session's are kept in memory, its own.
    focusedSessionId,
    urlLlmState: rawLlmState,
  });
  /** The focused session's models (the column's viewer, and the form's when it moves there). */
  const focusedViews = createMemo(() => sessionViews.of(focusedSessionId()));
  // The focused session's TUI and LLM views open the first time the column
  // shows them. A warm page (TDP-AREQ1) opens its terminal too, as a follower
  // (the View keeps its input off until the page is shown), so switching to
  // it is instant.
  createEffect(() => focusedViews()?.open(centerView()));
  const terminalOpened = () => focusedViews()?.terminalOpened() ?? false;
  const rawLlmOpened = () => focusedViews()?.llmOpened() ?? false;
  const terminalReadOnly = () => focusedViews()?.terminalReadOnly() ?? focusedSessionEnded();
  const terminalWsUrl = () => focusedViews()?.terminalWsUrl() ?? '';
  const terminalRecordingUrl = () => focusedViews()?.terminalRecordingUrl() ?? '';
  /** The focused session's LLM view model. */
  const rawLlm = () => focusedViews()?.llm;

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
  /** The focused session's fork name, when it is a fork: part of its displayed title. */
  const forkTitleName = createMemo(() => forkName(task(), branchOptions()));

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
    error =>
      relayedPanelErrorText(errorStatus(error), format(t`Failed to read the recorded changes`)),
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
   * The top bar's pie (TOP-12): the primary milestone file's share done (its
   * deliverables, else its milestones) and both ratios for the tooltip
   * ("9 of 19 deliverables · 0 of 3 milestones"); null without a plan.
   */
  const breadcrumbProgress = createMemo(() => {
    const progress = milestoneProgress().planProgress;
    if (!progress || progress.milestones.total <= 0) return null;
    return {
      fraction: progressFraction(progress),
      text: progressText(progress),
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
      deliverables: Array.from({ length: milestone.deliverables.total }, (_, index) => {
        const number = index + 1;
        const total = milestone.deliverables.total;
        return {
          // The API sends counts only: the deliverables are named by their position.
          text: format(
            t({
              comment: "A milestone's deliverable, by its position",
            })`Deliverable ${number} of ${total}`,
          ),
          done: index < milestone.deliverables.done,
        };
      }),
    }));
  });
  const [showTaskProgress, setShowTaskProgress] = createSignal(options.progressOpen ?? false);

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

  // `?at=<ms>`: the LLM traffic page's "Show in session timeline" moment,
  // which the activity timeline focuses (specs/LLM-Traffic-Visualizer.md).
  const timelineFocusMoment = () => {
    const at = services.router.searchParams()['at'];
    const moment = typeof at === 'string' ? Number(at) : NaN;
    return Number.isFinite(moment) && moment > 0 ? moment : undefined;
  };

  // The activity strip's scrub (TDP-AREQ7): a committed seek is the URL's
  // `?at=` (so it survives a reload and can be shared); a hover preview is a
  // moment of its own that leaving the strip clears. What each view shows is
  // the preview, else the seek; neither: live.
  const [scrubMode, setScrubModeSignal] = createSignal<ScrubMode>(readScrubSetting());
  const setScrubMode = (mode: ScrubMode) => {
    setScrubModeSignal(mode);
    saveScrubSetting(mode);
  };
  const [previewMs, setPreviewMs] = createSignal<number | undefined>();
  const viewMoment = () => previewMs() ?? timelineFocusMoment();
  const commitSeek = (ms: number) => {
    setPreviewMs(undefined);
    services.router.setSearchParams({ at: String(Math.round(ms)) }, { replace: true });
  };
  const backToLive = () => {
    setPreviewMs(undefined);
    services.router.setSearchParams({ at: undefined }, { replace: true });
  };
  const scrub = (ms: number | undefined, phase: 'preview' | 'commit' | 'cancel') => {
    if (phase === 'commit' && ms !== undefined) commitSeek(ms);
    else if (phase === 'preview') setPreviewMs(ms);
    else setPreviewMs(undefined);
  };
  /** The focused session's terminal keyframes (the TUI view's seek), one client per session. */
  const terminalKeyframes = createMemo(() => {
    const sessionId = focusedSessionId();
    if (!sessionId) return undefined;
    const standIn = services.terminal?.keyframes?.(sessionId);
    // The REST route's URL is built when the first seek asks, from the
    // session's events URL: its base, its session path and its query (the
    // active team's scoping) all carry over.
    const fetchKeyframes: FetchKeyframes =
      standIn ??
      ((atMs, have) =>
        restKeyframesAt(keyframesUrlFromEventsUrl(services.api.getSessionEventsUrl(sessionId)))(
          atMs,
          have,
        ));
    return createKeyframeClient(fetchKeyframes);
  });
  /**
   * LLM's GUI and TUI buttons (LTV-AREQ7): the centre view switches and
   * seeks to the exchange's moment, without navigating.
   */
  const showMomentIn = (view: 'activity' | 'terminal', ms: number) => {
    switchCenterView(view);
    commitSeek(ms);
  };
  /** The feed's LLM-request card: LLM at that exchange (by id when the card has it). */
  const openInRawLlm = (ms: number, exchangeId?: string) => {
    switchCenterView('raw-llm');
    if (exchangeId) rawLlm()?.select(exchangeId);
    else rawLlm()?.selectAt(ms);
  };
  // LLM: a seek selects the exchange of that moment (LTV-AREQ7).
  createEffect(
    on([viewMoment, centerView] as const, ([moment, view]) => {
      if (moment !== undefined && view === 'raw-llm') rawLlm()?.selectAt(moment);
    }),
  );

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
  // A chat the route names (its transcript, in place of the task's views). A
  // step-up the daemon asks before serving it is shown; once granted the
  // generation moves on and the transcript is read again (SDS6).
  const [historyStepUp, setHistoryStepUp] = createSignal<StepUpRequirement | null>(null);
  const [historyReadGeneration, setHistoryReadGeneration] = createSignal(0);
  const [activeChatSession, setActiveChatSession] =
    createSignal<ChatHistorySessionDetailDto | null>(null);
  /** The chat's turns as the activity feed draws them (`ConversationFeed`). */
  const activeChatTurns = createMemo(() => chatHistoryTurns(activeChatSession()?.turns ?? []));

  // Fetch the decrypted chat session when the route id resolves to a chat session.
  createEffect(() => {
    if (!clientMounted()) return;
    // The router hands us the path segment still percent-encoded, so a chat id
    // such as `gemini%3Aalice%40example.com%3A…` (the form deep links produce)
    // must be decoded once before it is re-encoded for the API call.
    const routeId = task() == null && !taskDetailsResolving() ? browserTaskId() : undefined;
    const targetId = routeId === undefined ? undefined : decodeRouteSegment(routeId);
    if (!targetId) {
      setActiveChatSession(null);
      return;
    }
    historyReadGeneration();
    let cancelled = false;
    void services.history.detail(targetId).then(({ detail, stepUp }) => {
      if (!cancelled) {
        if (stepUp) setHistoryStepUp(stepUp);
        setActiveChatSession(detail && detail.sessionKind === 'chat' ? detail : null);
      }
    });
    onCleanup(() => {
      cancelled = true;
    });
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
        setDiffError(describeApiError(error, format(t`Failed to inspect session diff`)));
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
          describeApiError(error, format(t`Failed to inspect session files`)),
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
  /** The session's branch, which the status bar shows (selectable, to copy). */
  const branchName = createMemo(() => task()?.vcs?.branch ?? null);
  // The pie popup's copy-branch button (the operator, 2026-11-19), over the
  // injected clipboard; "Copied" shows for a moment, a failure stays until
  // the next try (a refusal must not vanish before it is read).
  const [branchCopy, setBranchCopy] = createSignal<'idle' | 'copied' | 'failed'>('idle');
  let branchCopyTimer: ReturnType<typeof setTimeout> | undefined;
  const copyBranchName = async () => {
    const branch = branchName();
    if (!branch || !services.clipboard) return;
    let outcome: 'copied' | 'failed';
    try {
      await services.clipboard.writeText(branch);
      outcome = 'copied';
    } catch {
      outcome = 'failed';
    }
    setBranchCopy(outcome);
    if (branchCopyTimer) clearTimeout(branchCopyTimer);
    if (outcome === 'copied') branchCopyTimer = setTimeout(() => setBranchCopy('idle'), 1500);
  };
  onCleanup(() => {
    if (branchCopyTimer) clearTimeout(branchCopyTimer);
  });
  const canCopyBranch = () => !!services.clipboard;

  // The main session's model (the instructions card's centre group, the
  // operator 2026-11-19): its dialog, and the spend per model with the
  // sub-agents, over the injected model service.
  const modelSwitch = createModelSwitchVM(
    services.models,
    () => focusedSessionId(),
    options.modelDialog ?? {},
  );
  createEffect(
    on(
      () => focusedSessionId(),
      id => {
        if (!id || !services.models) return;
        void modelSwitch.load();
      },
    ),
  );
  // The spend per model comes from the status row's usage-summary stream (no one-shot read).
  createEffect(() => {
    const summary = statusChipsState().summary;
    modelSwitch.applySpend(summary ? spendByModelFromSummary(summary) : null);
  });
  /** The activity feed's sender of the agent's rows ("Opus 4.7"), from the session's agent. */
  const agentName = createMemo(() => agentDisplayName(task()?.agent));
  /** The session's model id: the tooltip of the sender when it names that model. */
  const agentModel = createMemo(() => agentModelId(task()?.agent));
  // A session restored by prompt replay (`contextReconstruction: "replay"`,
  // specs/Agent-Time-Travel.md) is marked with the server's warning.
  const contextReconstructionHint = createMemo(() =>
    buildTaskDetailsContextReconstructionHint(task()),
  );

  // The starting point is the first event of the activity timeline (the
  // operator, 2026-11-18: "The starting point is a timeline event"). Its
  // build (`GET /api/v1/starting-points/branch-maintenance/status`) and image
  // cleanup (`GET /api/v1/starting-points/gc/status`) are read once per
  // session that started from a starting point, never polled; a refused read
  // only leaves its part out.
  const startingPointSummary = createMemo(() => buildTaskDetailsStartingPointSummary(task()));
  const startingPointReadKey = createMemo(() =>
    startingPointSummary() ? browserTaskId() : undefined,
  );
  // Signals, not resources: the timeline must not wait (suspend) on them.
  const [branchMaintenanceStatusData, setBranchMaintenanceStatusData] =
    createSignal<BranchMaintenanceStatusResponse | null>(null);
  const [startingPointImageGcStatusData, setStartingPointImageGcStatusData] =
    createSignal<StartingPointImageGcStatusResponse | null>(null);
  createEffect(
    on(startingPointReadKey, key => {
      setBranchMaintenanceStatusData(null);
      setStartingPointImageGcStatusData(null);
      if (!key) return;
      let current = true;
      onCleanup(() => (current = false));
      services.api.getStartingPointBranchMaintenanceStatus().then(
        value => current && setBranchMaintenanceStatusData(value),
        () => undefined,
      );
      services.api.getStartingPointImageGcStatus().then(
        value => current && setStartingPointImageGcStatusData(value),
        () => undefined,
      );
    }),
  );
  const startingPointEvent = createMemo(
    () =>
      buildStartingPointEvent({
        summary: startingPointSummary(),
        maintenance: buildTaskDetailsStartingPointMaintenanceStatus({
          session: task(),
          status: branchMaintenanceStatusData(),
        }),
        imageGc: buildTaskDetailsStartingPointImageGcStatus(startingPointImageGcStatusData()),
        createdAt: task()?.createdAt,
      }),
    undefined,
    // A refresh of the session record that changes nothing keeps the same
    // event, so the card (and whether its details are open) stays.
    { equals: (a, b) => JSON.stringify(a) === JSON.stringify(b) },
  );

  // The focused session's contraction record (specs/WebUI-Task-Details-Page.md,
  // "The contraction record"): read once per focused session from its admitted
  // contract (`GET /api/v1/sessions/{id}/execution-contract`,
  // `contract.contraction`), never polled. A session without a contract (404),
  // or a refused read, shows no panel; a session that does not start from a
  // named starting point has no `contraction` and shows none either.
  const contractionReadKey = createMemo(() => (clientMounted() ? focusedSessionId() : undefined));
  // A signal, not a resource: the timeline must not wait (suspend) on it.
  const [executionContractData, setExecutionContractData] =
    createSignal<ExecutionContractRecord | null>(null);
  createEffect(
    on(contractionReadKey, sessionId => {
      setExecutionContractData(null);
      if (!sessionId) return;
      let current = true;
      onCleanup(() => (current = false));
      // `Promise.resolve().then` so a client without the read (a partial
      // fake) is a refused read, not a thrown effect.
      Promise.resolve()
        .then(() => services.api.getSessionExecutionContract(sessionId))
        .then(
          value => current && setExecutionContractData(value),
          () => undefined,
        );
    }),
  );
  const contractionPanel = createMemo(
    () => buildContractionPanel(executionContractData()),
    undefined,
    { equals: (a, b) => JSON.stringify(a) === JSON.stringify(b) },
  );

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
      const target = snapshot['id'];
      return typeof target === 'string'
        ? format(
            t({
              comment: 'HEAD is the Git revision; target is the snapshot compared with it',
            })`Compared with HEAD and ${target}; dirty in-place sessions can include changes that existed before this session.`,
          )
        : format(
            t({
              comment: 'HEAD is the Git revision',
            })`Compared with HEAD and the current worktree; dirty in-place sessions can include changes that existed before this session.`,
          );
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
            error: describeApiError(error, format(t`Failed to load diff`)),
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

  /** The focused session's open feedback requests (a request naming no session is the task's). */
  const focusedFeedbackRequests = createMemo((): FeedbackResponseItem[] => {
    const focused = focusedSessionId();
    // A Manager's reframed question is the asking session's (TDP-AREQ26): it
    // stands in its original's place on that session's page.
    return pendingFeedbackItems().filter(
      item =>
        !item.sessionId ||
        !focused ||
        item.sessionId === focused ||
        item.reframes?.sessionId === focused,
    );
  });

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
  // - halts-prevented is the number the session's host published
  //   (`preventedHaltsCount` below) — this page counts nothing.
  const recordedChanges = createMemo<SessionFsSnapshot[]>(
    () => sessionFsSnapshotsData.latest?.snapshots ?? [],
  );

  const sessionFootprint = createMemo<SessionSnapshotFootprint | null>(
    () => footprintOverride() ?? sessionFsSnapshotsData.latest?.footprint ?? null,
  );

  // The prevented-halts count the session's host published
  // (`specs/Prevented-Halts-Metric.md` PHM-AREQ1). It is computed once, by
  // `ah_analytics::SessionPreventedHalts` in the Agent Harbor daemon (or in the
  // process hosting the session), and arrives on the session event stream as a
  // `prevented_halts` publication; this page holds the last one it was given.
  //
  // `undefined` means "not yet told" and is shown as 0 by the chip. The
  // publication is a level, not an increment, so a reconnect or a second
  // publication of the same number is harmless, and the daemon publishes the
  // count folded over the session's stored history before the live tail — so a
  // session that already has episodes is never shown as 0 after the stream
  // opens.
  const [publishedPreventedHalts, setPublishedPreventedHalts] = createSignal<number | undefined>(
    undefined,
  );
  // The leaves (keys and counts) the same publication carried: the halts
  // popup's rows (SVSB-AREQ19), named from the server's leaf table below.
  const [publishedHaltLeaves, setPublishedHaltLeaves] = createSignal<PublishedLeaf[]>([]);
  // A new focused session has its own count; drop the previous one so the chip
  // never shows another session's number.
  createEffect(() => {
    focusedSessionId();
    setPublishedPreventedHalts(undefined);
    setPublishedHaltLeaves([]);
  });
  // The leaf names, `GET /api/v1/analytics/prevented-halt-leaves`, which the
  // server generates from the one table in code (`specs/Prevented-Halts-Metric.md`
  // § "Leaf counters and their names"): asked when the halts popup first
  // opens, as it is the same for every session, and again at an opening after
  // a failed read. Until it arrives, or when it cannot be read, the popup
  // lists the leaves by key.
  const [leafTableWanted, setLeafTableWanted] = createSignal(false);
  const [leafTable, { refetch: refetchLeafTable }] = createResource(
    () => leafTableWanted() || undefined,
    async (): Promise<PreventedHaltLeafTable | undefined> => {
      try {
        return await services.api.getPreventedHaltLeaves();
      } catch {
        return undefined;
      }
    },
  );
  const handleHaltsPopupOpen = () => {
    if (!leafTableWanted()) setLeafTableWanted(true);
    else if (!leafTable.loading && !leafTable.latest) void refetchLeafTable();
  };
  createEffect(() => {
    if (isServer) return;
    const sessionId = liveFocusedSessionId();
    if (!sessionId) return;
    // The same multiplexed subscription the activity timeline holds, so this
    // adds no connection; replayed recent events catch a publication that
    // arrived before this subscriber joined.
    const unsubscribe = services.events(
      sessionId,
      event => {
        const published = readPreventedHaltsPublication(event);
        if (published !== undefined) setPublishedPreventedHalts(published);
        const leaves = readPreventedHaltsLeaves(event);
        if (leaves !== undefined) setPublishedHaltLeaves(leaves);
      },
      { replayRecentEvents: true },
    );
    onCleanup(unsubscribe);
  });
  const preventedHaltsCount = createMemo(() => publishedPreventedHalts() ?? 0);

  const healthChips = createMemo(() => {
    const sessionId = focusedSessionId();
    if (!sessionId) return null;
    const footprint = sessionFootprint();
    const snapshots = sessionFsSnapshotsData.latest;
    return deriveTaskHealthChips({
      sessionId,
      preventedHalts: preventedHaltsCount(),
      preventedHaltLeaves: publishedHaltLeaves(),
      ...(leafTable.latest ? { leafTable: leafTable.latest } : {}),
      changesRecorded: footprint?.snapshotCount ?? recordedChanges().length,
      diskBytes: footprint?.totalNominalBytes ?? 0,
      // The TUI's rule (SVSB-AREQ1): the chip follows whether the session
      // takes snapshots, read from its recorded changes once they are in.
      recordsChanges: snapshots != null && snapshots.snapshotsDisabled !== true,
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

  // Why the last answer to a feedback request was not recorded, with the
  // answer itself: shown on the request's row and in its form, which stays
  // open, and sent again by the row's Retry.
  const [feedbackError, setFeedbackError] = createSignal<{
    id: string;
    message: string;
    response: unknown;
  } | null>(null);
  const [feedbackRetrying, setFeedbackRetrying] = createSignal<string | null>(null);
  /** Sends an answer; true once the server recorded it. */
  const handleFeedbackRespond = async (feedbackId: string, response: unknown): Promise<boolean> => {
    const id = taskScopedId();
    if (!id) return false;
    try {
      await services.api.respondToFeedback(id, feedbackId, { response });
      setFeedbackError(null);
      refetchFeedback();
      return true;
    } catch (error) {
      setFeedbackError({
        id: feedbackId,
        message: describeApiError(error, format(t`The answer was not recorded`)),
        response,
      });
      return false;
    }
  };
  /** Sends the answer that was not recorded again (the row's Retry). */
  const retryFeedbackRespond = async (feedbackId: string): Promise<boolean> => {
    const failed = feedbackError();
    if (!failed || failed.id !== feedbackId || feedbackRetrying()) return false;
    setFeedbackRetrying(feedbackId);
    try {
      return await handleFeedbackRespond(feedbackId, failed.response);
    } finally {
      setFeedbackRetrying(null);
    }
  };

  const handleSubmitPrompt = async (typed: string) => {
    const sessionId = focusedSessionId();
    if (!sessionId) return;
    // The composer's attachments ride along as a named line (the prompt route
    // takes text only), and leave the composer once the message is sent.
    const note = attachmentsNote(composer.attachments());
    const text = note ? `${typed}\n\n${note}` : typed;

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
        composer.clear();
        refetchTaskSessions();
        refetchSessionTimeline();
        setPromptSubmissionState('confirmed');
        window.setTimeout(() => setPromptSubmissionState('idle'), 1200);
        return;
      }

      const response = await services.api.promptSession(sessionId, text);
      if (response.accepted) composer.clear();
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
    setPendingBranchPoint({
      position,
      momentId: sessionMomentId,
      ...(momentId ? { cardId: momentId } : {}),
    });
    setSelectedBranchId(null);
  };

  /** Drops the pending fork: the feed and the composer return to normal. */
  const cancelPendingBranch = () => setPendingBranchPoint(null);
  /** The feed card the pending fork follows (its marker and dimming), if any. */
  const pendingForkCardId = () => pendingBranchPoint()?.cardId ?? null;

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
    // A recorded moment has no feed card to mark: the composer shows the fork.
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
        error: error instanceof Error ? error.message : format(t`Failed to load file`),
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
      // Shown as the export's error (`setExportError`, below).
      if (lines.length === 0) throw new Error(format(t`The terminal recorded no text`));
      const text = terminalTranscriptText(lines);
      triggerConversationDownload(
        new Blob([text], { type: 'text/plain; charset=utf-8' }),
        `session-${sessionId.replace(/[^A-Za-z0-9._-]+/g, '_')}-terminal.txt`,
      );
    } catch (error) {
      setExportError(error instanceof Error ? error.message : format(t`Export failed`));
    } finally {
      setExportingFormat(null);
    }
  };

  const handleConversationExport = async (exportFormat: ConversationExportDownloadFormat) => {
    const sessionId = focusedSessionId();
    if (!sessionId || exportingFormat() != null) return;

    setExportingFormat(exportFormat);
    setExportError(null);
    try {
      const document = await services.api.exportConversationDocument(sessionId, exportFormat);
      triggerConversationDownload(document.blob, document.filename);
    } catch (error) {
      setExportError(error instanceof Error ? error.message : format(t`Export failed`));
    } finally {
      setExportingFormat(null);
    }
  };

  // SSE-driven modified-file state. The ActivityFeed component owns the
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

  /**
   * The composers' autocomplete (WAC-AREQ2): a running session's, completing
   * against the focused session's own workspace (its agent's commands, no
   * shell palette); the Manager popup's against the Manager's session.
   */
  const sessionAutocomplete = (sessionId: () => string | undefined) =>
    services.autocomplete
      ? new AutocompleteVM({
          service: services.autocomplete,
          context: () => {
            const id = sessionId();
            const repoUrl = task()?.vcs?.repo_url;
            return {
              mode: 'session' as const,
              ...(id ? { sessionId: id } : {}),
              ...(repoUrl ? { repositoryUrl: repoUrl } : {}),
            };
          },
        })
      : undefined;
  const composerAutocomplete = sessionAutocomplete(() => focusedSessionId() ?? undefined);
  const managerAutocomplete = sessionAutocomplete(() => managerFollowup.managerAgent()?.id);
  onCleanup(() => {
    composerAutocomplete?.dispose();
    managerAutocomplete?.dispose();
  });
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
  /**
   * Who asks a feedback request, as its row and form name it (TDP-AREQ22,
   * amended 2026-11-19, later): the asking session's agent, else its role,
   * else the focused session's agent.
   */
  const feedbackRequestAsker = (item: FeedbackResponseItem): string => {
    const sessions = sessionOptions();
    const index = sessions.findIndex(session => session.id === item.sessionId);
    const session = index >= 0 ? sessions[index] : undefined;
    if (session) {
      return (
        formatAgentLabel(taskSessionAgent(session)) ?? taskSessionRoleTitle(session.role, index)
      );
    }
    return (
      focusedAgentLabel() ?? format(t({ comment: 'Who asks a question, when unknown' })`The agent`)
    );
  };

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

  // Whether any file changed at all: an empty list is then the filters' doing.
  const anyChangedFiles = () => hasLiveFiles() || (diffModifiedFiles()?.length ?? 0) > 0;
  const modifiedFilesEmptyState = createMemo(() =>
    fileInspectionEmptyState(fileInspectionError(), fileInspectionLoading(), anyChangedFiles()),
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

  /**
   * The top bar search box's kinds of item (specs/Hub-Synced-Session-Search.md,
   * HSS4; its hits drop down under the box, no modal, the operator
   * 2026-11-19): the hub's sessions, and, for free text, the documents of the
   * task's workspace from its semantic index (the stand-in's index over the
   * fixture in Storybook). A document opens in the files view, as a link to
   * it would.
   */
  const sessionsSearchSource = services.search
    ? createSessionsSearchSource(services.search.searchSessions)
    : null;
  const documentsSearchSource: SearchSource = {
    id: 'documents',
    items: 'documents',
    // A getter: the label is worded in the locale shown when it is read.
    get label() {
      return format(
        t({ comment: "The search box's kind of hit: the workspace's documents" })`Docs`,
      );
    },
    search: async request => {
      const path = workspacePath();
      if (!path) return [];
      const response = await services.api.semanticSearch({
        workspacePath: path,
        query: request.query,
        limit: 8,
      });
      return response.results.map(result => ({
        key: `document:${result.document.id}`,
        kind: result.document.docType,
        title: result.document.title ?? result.document.sourcePath,
        excerpt: result.snippet
          ? `${result.document.sourcePath} · ${result.snippet}`
          : result.document.sourcePath,
        badges: [],
        run: () => handleOpenFileLink({ path: result.document.id }),
        links: [],
      }));
    },
  };
  const searchSources = createMemo((): SearchSource[] => [
    ...(sessionsSearchSource ? [sessionsSearchSource] : []),
    ...(workspacePath() ? [documentsSearchSource] : []),
  ]);
  /** The values the search box completes after `key:` (hosts, agents, repositories). */
  const searchValues = services.search?.values;
  /** Opens a search hit's page. */
  const openSearchHit = (href: string) => navigate(href);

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
  const handleOpenTerminalSession = (id: string) => navigate(`/tasks/${encodeURIComponent(id)}`);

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

  // The left sidebar, the home page's own: it highlights the session on screen
  // (and the initiative and campaign that hold it), and reads only while this
  // page is the one shown (a warm page does not).
  const sidebar = createWorkspaceSidebarVM(services.sidebar, {
    selection: () => {
      const id = focusedSessionId() ?? taskId();
      return id ? { kind: 'session', id } : null;
    },
    fullWidth: () => expandedSidebar() === 'left',
    active: () => active() && clientMounted(),
  });

  // A Manager's reframed question (TDP-AREQ26): its page state, which the
  // View reads (the landed-on form, the embedded view, the top bar's pair).
  const reframed = createReframedQuestionState({
    inbox: useInbox(),
    active,
    focusedSessionId,
    focusedSessionStatus,
    sessionOptions,
    focusedFeedbackRequests,
    openFeedbackId,
    setOpenFeedbackId,
    feedbackRequestAsker,
    managerComposing,
    managerProposal,
    activeAgents: managerFollowup.activeAgents,
    focusedAgentId: managerFollowup.focusedAgentId,
    setFocusedAgentId: managerFollowup.setFocusedAgentId,
    centerView,
    openView: (sessionId, view) => sessionViews.of(sessionId)?.open(view),
  });
  bindManagerViewSession(() => reframed.managerSessionId);

  // The terminal the column shows: the Manager's beside its reframed
  // question, else the focused session's. The column's watch-only box shows
  // and changes that session's own value.
  const columnViews = () =>
    reframed.managerTranscriptShown()
      ? sessionViews.of(reframed.managerSessionId())
      : focusedViews();
  const terminalWatchOnly = () => columnViews()?.watchOnly() ?? focusedWatchOnlyChoice();
  const setTerminalWatchOnly = (on: boolean) => {
    const views = columnViews();
    views?.setWatchOnly(on);
    if (!views || views.sessionId === focusedSessionId()) setFocusedWatchOnlyChoice(on);
  };
  /** Whether the column's terminal has no live agent (no watch-only box then). */
  const columnTerminalEnded = () => columnViews()?.terminalEnded() ?? focusedSessionEnded();

  return {
    composerAutocomplete,
    managerAutocomplete,
    answerQuestion,
    /** The left sidebar, the same as the home page's. */
    sidebar,
    menuSections,
    /** The breadcrumb's workspace switcher (its list and template picker). */
    workspaceSwitcher: services.workspaceSwitcher,
    api: services.api,
    events: services.events,
    activeChatSession,
    activeChatTurns,
    branchOptions,
    forkTitleName,
    capabilities,
    centerView,
    clientMounted,
    contextFilesGrouped,
    contextFilesTotalCount,
    contextReconstructionHint,
    /** The starting point as the activity timeline's first event; null when none. */
    startingPointEvent,
    /** The focused session's contraction record, after the starting point; null when none. */
    contractionPanel,
    displayedDiffSummary,
    domainApprovals,
    exportError,
    exportingFormat,
    filePreviews,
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
    feedbackError,
    feedbackRetrying,
    retryFeedbackRespond,
    handleFileClick,
    handleHealthChipActivate,
    handleHaltsPopupOpen,
    handleLoadFullFile,
    handleNavigateToFile,
    handleOpenFileLink,
    searchSources,
    searchValues,
    openSearchHit,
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
    cancelPendingBranch,
    pendingForkCardId,
    healthChips,
    historyStepUp,
    initialActivityEvents,
    initialActivityEventsOwnerSessionId,
    isFilesVisible,
    isTaskListVisible,
    /** The shell hid a sidebar for the width; the user's choice stays. */
    hideSidebar: shownSidebars.onSidebarHide,
    /** The window is wide enough again: what the width hid shows again. */
    sidebarsFit: shownSidebars.onSidebarsFit,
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
    /** The right sidebar's service (the changes sidebar, branch scope). */
    changesApi: services.changes,
    /** A file a milestone names (Key Source Files, a test): its diff, else read-only. */
    openReviewFile: (path: string) => handleOpenFileLink({ path }),
    reviewTab: options.reviewTab,
    filesListPinned: options.filesListPinned ?? false,
    setFootprintOverride,
    setHistoryReadGeneration,
    setHistoryStepUp,
    setOpenedReadonlyFile,
    setRecordingHadNoTerminal,
    setSearchQuery,
    setOpenFeedbackId,
    composer,
    composerModels,
    setComposerModels,
    setShowSnapshotBrowser,
    setStatusFilter,
    setStreamTerminalSessionId,
    setTaskListVisible,
    setTerminalGrid,
    /** Changes watch-only for the session whose terminal the column shows. */
    setTerminalWatchOnly,
    sharingPolicy,
    openFeedbackId,
    focusedFeedbackRequests,
    stopManagerComposing,
    reframed,
    /**
     * The Instructions Card's send: to the Manager while the column shows its
     * transcript (TDP-AREQ26: the card follows the pair), else to the
     * focused session.
     */
    submitComposer: (text: string) =>
      reframed.managerTranscriptShown()
        ? managerFollowup.submitManagerInstruction(text).then(() => undefined)
        : handleSubmitPrompt(text),
    feedbackRequestAsker,
    showSnapshotBrowser,
    statusChips,
    contextBreakdown,
    accountPopup,
    statusFilter,
    sudoApprovals,
    suggestions,
    switchCenterView,
    centerViewChoice,
    task,
    taskDetailsLayout,
    taskDetailsResolving,
    sessionlessTask,
    taskId,
    terminalGrid,
    terminalLinkSpans,
    terminalTextSpans,
    terminalOpened,
    terminalReadOnly,
    terminalViewerSize,
    setTerminalViewerSize,
    setPageRoot,
    loadLlmTrafficAvailability,
    /** The focused session's LLM view model (its LLM traffic). */
    rawLlm,
    /**
     * A session's terminal and LLM-traffic models, while it is on the page
     * (the focused session, and the Manager's fork beside a reframed question).
     */
    sessionViews: sessionViews.of,
    showMomentIn,
    openInRawLlm,
    rawLlmOpened,
    terminalRecordingUrl,
    /** Opens the recording playback's stream; absent: the browser's `EventSource`. */
    createTerminalEventSource: services.terminal
      ? (url: string) => services.terminal!.createEventSource(url)
      : undefined,
    /** Opens the live terminal's socket; absent: the browser's `WebSocket`. */
    createTerminalSocket: services.terminal?.createSocket
      ? (url: string) => services.terminal!.createSocket!(url)
      : undefined,
    terminalViewLayout,
    /** Watch-only of the session whose terminal the column shows. */
    terminalWatchOnly,
    columnTerminalEnded,
    terminalWsUrl,
    timelineBusyMoment,
    timelineFocusMoment,
    timelineSeek,
    upgradeState,
    workspaceName,
    workspacePath,
    branchName,
    branchCopy,
    copyBranchName,
    canCopyBranch,
    modelSwitch,
    usagePopup: options.usagePopup,
    agentName,
    agentModel,
    breadcrumbProgress,
    progressMilestones,
    showTaskProgress,
    setShowTaskProgress,
    handleTerminalTextExport,
    stripViewingMs,
    scrubMode,
    setScrubMode,
    scrub,
    viewMoment,
    backToLive,
    terminalKeyframes,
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
