/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task details page View (WTA-AREQ3 and WTA-AREQ8): the page's markup,
 * rendered from a `TaskDetailsPageVM`. The production route and the Storybook
 * page stories render this same component. Extracted mechanically from the
 * route component.
 */

import { Present } from '../../lib/Present';
import { answerOwnedQuestion, sessionClosedToAnswers } from '../../lib/answer-owned-question';
import { SIGN_IN_COMMAND } from '../../lib/chat-history-access';
import { StepUpPrompt } from '../../components/data-access/StepUpPrompt';
import { formatLastActivity } from '../../lib/chat-history-time';
import { Show, For, createEffect, createMemo, type JSX } from 'solid-js';
import { addHistoryQueryFilterValue } from '@agent-harbor/webui-shared/lib/history-query-edit';
import {
  sessionFsSnapshotsToBrowserSnapshots,
  sessionFsSnapshotsToProviderStatus,
  agentHarborFsBranchesToBrowserBranches,
} from '@agent-harbor/webui-shared/viewmodel/snapshot-vm';
import { staleMessage } from '../../viewmodel/session-list-state-vm';
import { OpenedFileReadonly } from '../../components/task-details/OpenedFileReadonly';
import { ModifiedFiles } from '../../components/task-details/ModifiedFiles';
import { ActivityTimeline } from '../../components/task-details/ActivityTimeline';
import { TerminalPanel } from '../../components/task-details/TerminalPanel';
import { InboxItemStrip } from '../../components/task-details/InboxItemStrip';
import { TaskPriorityLight } from '../../components/task-details/TaskPriorityLight';
import { HamburgerMenu } from '../../components/layout/HamburgerMenu';
import { SessionHandleChip } from '@agent-harbor/webui-shared/components/task-details/SessionHandleChip';
import { StatusRowChips } from '@agent-harbor/webui-shared/components/task-details/StatusRowChips';
import { InboxNavigation } from '../../components/common/InboxNavigation';
import { InstructionsCard } from '../../components/task-details/InstructionsCard';
import { FileDiff } from '../../components/task-details/FileDiff';
import { TaskDiffSummary } from '../../components/task-details/TaskDiffSummary';
import { MilestoneDetailView } from '../../components/task-details/MilestoneProgress';
import { FeedbackBadge } from '../../components/task-details/FeedbackBadge';
import { FeedbackResponse } from '../../components/task-details/FeedbackResponse';
import { SemanticSearchPanel } from '../../components/task-details/SemanticSearchPanel';
import { ContextFilesPanel } from '../../components/task-details/ContextFilesPanel';
import { SessionBreadcrumbs } from '../../components/task-details/SessionBreadcrumbs';
import { ShareControl } from '../../components/task-details/ShareControl';
import { ManagerPopupHeader } from '../../components/task-details/ManagerPopupHeader';
import { ActivityStrip } from '../../components/task-details/ActivityStrip';
import { OpenInIdeButton } from '../../components/task-details/OpenInIdeButton';
import { LlmTrafficButton } from '../../components/llm-traffic/LlmTrafficButton';
import { SnapshotBrowser } from '../../components/task-details/SnapshotBrowser';
import { TaskHealthChips } from '../../components/task-details/TaskHealthChips';
import { StartingPointSummary } from '../../components/task-details/StartingPointSummary';
import { ContextReconstructionHint } from '../../components/task-details/ContextReconstructionHint';
import { SessionUpgradeBadges } from '../../components/common/SessionUpgradeBadges';
import { StartingPointMaintenanceStatus } from '../../components/task-details/StartingPointMaintenanceStatus';
import { StartingPointImageGcStatus } from '../../components/task-details/StartingPointImageGcStatus';
import {
  TaskDetailsShell,
  TaskDetailsSidebarToggleButton,
} from '../../components/task-details/TaskDetailsShell';
import { TaskListItem } from '../../components/task-details/TaskListItem';
import { HistorySearch } from '../../components/task-details/HistorySearch';
import { SudoApprovalCard } from '../../components/task-details/cards/SudoApprovalCard';
import { DomainApprovalCard } from '../../components/task-details/cards/DomainApprovalCard';
import { SuggestionCard } from '../../components/task-details/cards/SuggestionCard';
import { ApprovalRequestCard } from '../../components/task-details/cards/ApprovalRequestCard';
import { LoginRequiredCard } from '../../components/task-details/cards/LoginRequiredCard';
import { promptDisplayTitle } from '../../viewmodel/session-card-vm';
import { compactCostChip } from '@agent-harbor/webui-shared/viewmodel/watch-stream-vm';
import { useOptionalSession } from '../../contexts/SessionContext';
import { Markdown } from '../../components/markdown/Markdown';
import { CitationChips } from '../../components/markdown/CitationChips';
import { buildTaskDetailsSessionOptionLabel } from '../../viewmodel/task-details-route-breadcrumbs-vm';
import type { ChatHistorySessionDetailDto } from './history-types';
import type { TaskDetailsPageVM } from './task-details-page-vm';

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
    status === 'interrupted' ||
    status === 'finished' ||
    status === 'reclaimed'
  );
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

export function TaskDetailsLoadingPageView(props: { taskId?: string | undefined }): JSX.Element {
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
export function TaskDetailsPageView(props: { vm: TaskDetailsPageVM }) {
  // The sidebar's session rows (M12a; WUI-AREQ1 exception) show the compact cost chip of
  // the session's list item `cost`, in the figure the Show real cost choice selects. The
  // list is the one the provider already holds; a view without a provider shows no chip.
  const listedSessions = useOptionalSession();
  const listedCosts = createMemo(
    () =>
      new Map(
        (listedSessions?.sessionsData().items ?? []).map(item => [item.id, item.cost] as const),
      ),
  );
  const sidebarCostChip = (sessionId: string) =>
    compactCostChip(listedCosts().get(sessionId), statusChips.state().showRealCost);
  const {
    api,
    answerQuestion,
    menuSections,
    events,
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
    focusedSessionHandle,
    focusedSessionId,
    focusedSessionIsTerminal,
    focusedSessionStatus,
    focusedTaskSession,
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
    refetchSessionFsSnapshots,
    requestSessionFileDiff,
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
    setFilesVisible,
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
    loadLlmTrafficAvailability,
    task,
    taskDetailsLayout,
    taskDetailsResolving,
    taskId,
    terminalEnded,
    terminalGrid,
    terminalLinkSpans,
    terminalOpened,
    setTerminalViewerSize,
    setPageRoot,
    terminalReadOnly,
    terminalRecordingUrl,
    terminalViewLayout,
    terminalWatchOnly,
    terminalWsUrl,
    timelineFocusMoment,
    timelineSeek,
    upgradeState,
    workspacePath,
  } = props.vm;

  return (
    <Show
      when={task() || activeChatSession()}
      fallback={
        <Show
          when={!taskDetailsResolving()}
          fallback={<TaskDetailsLoadingPageView taskId={taskId()} />}
        >
          <TaskDetailsNotFoundState />
        </Show>
      }
    >
      <div
        class="flex h-full min-h-0 min-w-0 flex-col overflow-hidden bg-surface-page"
        ref={element => setPageRoot(element)}
        data-testid="task-details"
        data-center-view={centerView()}
        data-session-status={focusedSessionStatus() ?? ''}
      >
        {/* Task detail header (TDP-AREQ2, TDP-AREQ5, TDP-AREQ8, TDP-AREQ9): one row of
            controls (sidebar toggle, menu, priority light, the single breadcrumb,
            inbox, search, sidebar toggle) and, below it, a separate wrapping row
            for the secondary chips and actions, so nothing can paint over the
            breadcrumb however narrow the window is. */}
        <header class="border-b border-bdr bg-surface-card" data-testid="task-details-header">
          <div
            class="flex min-w-0 items-center gap-2 px-2 py-1.5 sm:px-4"
            data-testid="task-details-header-main"
          >
            <TaskDetailsSidebarToggleButton
              side="left"
              active={taskDetailsLayout().isTaskListVisible}
              onClick={() => setTaskListVisible(visible => !visible)}
            />
            <HamburgerMenu sections={menuSections()} isActive={() => false} />
            <Present when={focusedSessionId()}>
              {sessionId => (
                <TaskPriorityLight
                  sessionId={sessionId()}
                  priority={task()?.priority}
                  active={active()}
                />
              )}
            </Present>
            <div class="min-w-0 flex-1">
              <SessionBreadcrumbs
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
                onNavigate={id => navigate(`/tasks/${encodeURIComponent(id)}`)}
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
              class="flex flex-none items-center gap-1.5"
              data-testid="task-details-header-controls"
            >
              <InboxNavigation />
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
          <div
            class="flex min-w-0 flex-wrap items-center gap-1.5 border-t border-bdr-subtle px-2 py-1 empty:hidden sm:px-4"
            data-testid="task-details-header-info"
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

            {/* WSID-AREQ1: the handle the server sent, beside the agent label. */}
            <Show when={focusedSessionHandle()}>
              {handle => <SessionHandleChip handle={handle()} />}
            </Show>

            {/* Live Upgrades: the upgrade state and `reconnecting`, as the
                session list shows them. */}
            <SessionUpgradeBadges state={upgradeState()} class="text-xs" />

            <Show when={healthChips()}>
              <TaskHealthChips chips={healthChips()!} onActivate={handleHealthChipActivate} />
            </Show>

            {/* WPAR-AREQ1, WPAR-AREQ2: cost, spending rate and context, after the halts and
                changes chips (the runway chip of WPAR-AREQ3 goes between the rate and the
                context). Each opens its popup; none shows without a usage source. */}
            <StatusRowChips
              chips={statusChips.chips()}
              costPopup={statusChips.costPopup()}
              contextPopup={statusChips.contextPopup()}
              contextBreakdown={contextBreakdown.view()}
              onContextOpen={contextBreakdown.open}
              onContextRefresh={contextBreakdown.refresh}
              onContextTick={contextBreakdown.tick}
              onShowRealCostChange={value => void statusChips.setShowRealCost(value)}
              preferenceError={statusChips.state().preferenceError}
            />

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
                client={api}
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
                preferencesClient={api}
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

            {/* The session's LLM traffic (specs/LLM-Traffic-Visualizer.md); gray, with
                the reason, when there is none (specs/LLM-Traffic-Sources.md). */}
            <Present when={focusedSessionId()}>
              {sessionId => (
                <LlmTrafficButton
                  sessionId={sessionId()}
                  loadAvailability={loadLlmTrafficAvailability}
                />
              )}
            </Present>

            <Show when={exportError()}>
              <span class="text-xs text-status-error" data-testid="conversation-export-error">
                {exportError()}
              </span>
            </Show>
          </div>
          {/* TDP-AREQ7: the session timeline, the bottom edge of the header. */}
          <Present when={activityStrip()}>
            {strip => (
              <div class="hidden px-0 sm:block" data-testid="task-details-activity-strip">
                <ActivityStrip
                  startMs={strip().startMs}
                  endMs={strip().endMs}
                  idleSpans={strip().idleSpans}
                  events={strip().events}
                  nowMs={Date.now()}
                  onLink={followActivityLink}
                  onCreateBranch={event => {
                    if (event.momentId) handleScrubberBranch(event.momentId);
                  }}
                />
              </div>
            )}
          </Present>
        </header>

        {/* Inbox Prioritization M5: the focused session's priority and
            warmth, and its inbox explanation while it waits. */}
        <Show when={focusedSessionId()} keyed>
          {sessionId => (
            <InboxItemStrip
              sessionId={sessionId}
              cacheWarmth={task()?.cacheWarmth}
              active={active()}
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
                <Present when={historyStepUp()}>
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
                </Present>
                <Show when={sidebarListStale() && !historySignInRequired() && !historyStepUp()}>
                  {/* TDP-AREQ12: a refused or failed read keeps the last good list and says so. */}
                  <div
                    role="status"
                    data-testid="sessions-list-stale"
                    class="mb-2 flex items-center justify-between gap-2 rounded-lg border border-bdr bg-surface-card px-3 py-2 text-xs text-secondary"
                  >
                    <span>
                      {staleMessage(sidebarListStale()!.reason, sidebarListStale()!.error)}
                    </span>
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
                  {item => <TaskListItem {...item} costChip={sidebarCostChip(item.sessionId)} />}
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
                          <Present when={formatLastActivity(chatItem.updatedAt)}>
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
                          </Present>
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
                <Present when={timelineSeek()}>
                  {seek => (
                    <div
                      class="truncate border-b border-bdr px-3 py-1 text-[11px] text-muted"
                      data-testid="timeline-seek-readonly"
                      title={seek().mountPath}
                    >
                      Read-only snapshot {seek().snapshotId}
                    </div>
                  )}
                </Present>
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
                          subscribeToSessionEvents={events}
                          sessionStatus={focusedSessionStatus()!}
                          initialEvents={initialActivityEvents}
                          initialEventsOwnerSessionId={initialActivityEventsOwnerSessionId}
                          class="min-h-0 flex-1"
                          onAnswerQuestion={answerOwnedQuestion(
                            ownerSessionId,
                            focusedSessionId,
                            // Only `cancelled` and `reclaimed` close a
                            // question; after any other final status it is
                            // still answered here, and answering resumes the
                            // session (NI-OD5, § A question outlives its
                            // agent).
                            () =>
                              sessionClosedToAnswers(
                                focusedSessionIsTerminal(),
                                focusedSessionStatus(),
                              ),
                            answerQuestion,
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
                      class="min-h-0 min-w-0 flex-1 overflow-auto"
                      classList={{ hidden: centerView() !== 'terminal' }}
                      ref={hiddenWhen(() => centerView() !== 'terminal')}
                      aria-hidden={centerView() !== 'terminal' ? 'true' : undefined}
                      data-testid="center-view-terminal"
                      data-terminal-grid-cols={terminalGrid().cols}
                      data-terminal-grid-rows={terminalGrid().rows}
                      data-terminal-scroll={terminalViewLayout().scroll ? 'true' : 'false'}
                      data-terminal-letterbox={terminalViewLayout().letterbox ? 'true' : 'false'}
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
                          onViewerSize={setTerminalViewerSize}
                          inputEnabled={active()}
                          spans={terminalLinkSpans()}
                          onOpenFileLink={handleOpenTerminalFileLink}
                          linkResolver={terminalLinkResolver}
                          onOpenSession={handleOpenTerminalSession}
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
                <Show when={approvalRequests.hasPending()}>
                  <div class="border-t border-bdr px-3 py-2" data-testid="approval-request-host">
                    <ApprovalRequestCard
                      vm={approvalRequests.vm}
                      revision={approvalRequests.requests}
                      onResolved={() => approvalRequests.sync()}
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
              <Present when={openedReadonlyFile()}>
                {opened => (
                  <OpenedFileReadonly
                    opened={opened()}
                    onClose={() => setOpenedReadonlyFile(null)}
                  />
                )}
              </Present>
              <Present when={displayedDiffSummary()}>
                {summary => <TaskDiffSummary data={summary()} />}
              </Present>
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
