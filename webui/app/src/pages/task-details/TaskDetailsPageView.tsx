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
import { Show, For, createEffect, getOwner, runWithOwner, untrack, type JSX } from 'solid-js';
import { addHistoryQueryFilterValue } from '@agent-harbor/webui-shared/lib/history-query-edit';
import {
  sessionFsSnapshotsToBrowserSnapshots,
  sessionFsSnapshotsToProviderStatus,
  agentHarborFsBranchesToBrowserBranches,
} from '@agent-harbor/webui-shared/viewmodel/snapshot-vm';
import { staleMessage } from '../../viewmodel/session-list-state-vm';
import { OpenedFileReadonly } from '../../components/task-details/OpenedFileReadonly';
import { ChangesSidebar } from '../../components/changes-sidebar/ChangesSidebar';
import { ChangedFilesPanel } from '../../components/changes-sidebar/ChangedFilesPanel';
import { ActivityTimeline } from '../../components/task-details/ActivityTimeline';
import { TerminalPanel } from '../../components/task-details/TerminalPanel';
import { InboxItemStrip } from '../../components/task-details/InboxItemStrip';
import { SessionBudgetPause } from '../../components/task-details/SessionBudgetPause';
import {
  TaskPriorityLight,
  createSessionPriority,
} from '../../components/task-details/TaskPriorityLight';
import { TaskProgressViewer } from '../../components/task-details/TaskProgressViewer';
import {
  PageTopBar,
  TopBarIconButton,
  TopBarSearch,
} from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import {
  PageStatusBar,
  STATUS_BAR_CHIP_CLASS,
  StatusBarDivider,
} from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';
import { LlmTrafficTab } from './LlmTrafficTab';
import { HamburgerMenu } from '../../components/layout/HamburgerMenu';
import { SessionHandleChip } from '@agent-harbor/webui-shared/components/task-details/SessionHandleChip';
import { StatusRowChips } from '@agent-harbor/webui-shared/components/task-details/StatusRowChips';
import { InboxNavigation } from '../../components/common/InboxNavigation';
import { InstructionsCard } from '../../components/task-details/InstructionsCard';
import { MilestoneDetailView } from '../../components/task-details/MilestoneProgress';
import { FeedbackBadge } from '../../components/task-details/FeedbackBadge';
import { FeedbackResponse } from '../../components/task-details/FeedbackResponse';
import { SemanticSearchPanel } from '../../components/task-details/SemanticSearchPanel';
import { ContextFilesPanel } from '../../components/task-details/ContextFilesPanel';
import {
  ActiveAgentsPill,
  SessionBreadcrumbs,
} from '../../components/task-details/SessionBreadcrumbs';
import { ProgressDot, progressDotTone } from '../../components/task-details/ProgressDot';
import { ShareControl } from '../../components/task-details/ShareControl';
import { PageWorkspaceSwitcher } from '../../components/layout/PageWorkspaceSwitcher';
import { ManagerPopupHeader } from '../../components/task-details/ManagerPopupHeader';
import { ActivityStrip } from '../../components/task-details/ActivityStrip';
import { OpenInIdeButton } from '../../components/task-details/OpenInIdeButton';
import { SnapshotBrowser } from '../../components/task-details/SnapshotBrowser';
import { TaskHealthChips } from '../../components/task-details/TaskHealthChips';
import { ContextReconstructionHint } from '../../components/task-details/ContextReconstructionHint';
import { SessionUpgradeBadges } from '../../components/common/SessionUpgradeBadges';
import {
  TaskDetailsShell,
  TaskDetailsSidebarToggleButton,
} from '../../components/task-details/TaskDetailsShell';
import { TaskListItem } from '../../components/task-details/TaskListItem';
import { ConversationTurnCard } from '../../components/task-details/ConversationTurnCard';
import { HistorySearch } from '../../components/task-details/HistorySearch';
import { SudoApprovalCard } from '../../components/task-details/cards/SudoApprovalCard';
import { DomainApprovalCard } from '../../components/task-details/cards/DomainApprovalCard';
import { SuggestionCard } from '../../components/task-details/cards/SuggestionCard';
import { ApprovalRequestCard } from '../../components/task-details/cards/ApprovalRequestCard';
import { LoginRequiredCard } from '../../components/task-details/cards/LoginRequiredCard';
import { promptDisplayTitle } from '../../viewmodel/session-card-vm';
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

const CENTER_TAB_CLASS = 'rounded px-2.5 py-1 text-xs font-medium transition-colors';
const CENTER_TAB_SELECTED = 'bg-brand/15 text-brand shadow-sm';
const CENTER_TAB_IDLE = 'text-secondary hover:bg-surface-hover hover:text-primary';

function ExportButton(props: {
  label: string;
  title: string;
  testId: string;
  busy: boolean;
  disabled: boolean;
  onClick: () => void;
}): JSX.Element {
  return (
    <button
      onClick={props.onClick}
      disabled={props.disabled}
      type="button"
      title={props.title}
      class="inline-flex h-7 flex-none items-center gap-1 rounded-md px-2 text-xs text-secondary transition-colors duration-150 hover:bg-surface-hover hover:text-brand focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand/60 disabled:cursor-not-allowed disabled:opacity-50"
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
            <ConversationTurnCard
              speaker={turn.role}
              role={turn.role}
              mine={turn.role === 'user'}
              content={turn.content}
              model={turn.model}
              timestamp={turn.timestamp}
              citations={turn.citations}
            />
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
  const {
    api,
    answerQuestion,
    menuSections,
    workspaceSwitcher,
    expandedSidebar,
    setExpandedSidebar,
    toggleFilesFullWidth,
    filesListPinned,
    events,
    activeChatSession,
    branchOptions,
    capabilities,
    centerView,
    clientMounted,
    contextFilesGrouped,
    contextFilesTotalCount,
    contextReconstructionHint,
    domainApprovals,
    exportError,
    exportingFormat,
    filteredCodingTaskHistoryItems,
    filePreviews,
    filteredModifiedFiles,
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
    handleHealthChipActivate,
    handleLoadFullFile,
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
    setSelectedChatSessionId,
    setShowFeedbackPanel,
    setShowSemanticSearch,
    setShowSnapshotBrowser,
    setSidebarSearchQuery,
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
    statusChips,
    contextBreakdown,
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
    changesApi,
    reviewTab,
    openReviewFile,
  } = props.vm;

  // The focused session's priority: the breadcrumb's light shows and sets it.
  const priority = createSessionPriority(
    () => focusedSessionId(),
    () => task()?.priority,
  );

  // The right sidebar, built once, under the page, the first time the shell shows it:
  // a JSX prop would otherwise be built again (and remount, and read again) whenever
  // the shell re-reads it.
  const pageOwner = getOwner();
  let builtReviewSidebar: JSX.Element | undefined;
  const reviewSidebar = (): JSX.Element =>
    (builtReviewSidebar ??= runWithOwner(pageOwner, () =>
      untrack(() => (
        <div class="flex min-h-0 flex-1 flex-col" data-testid="task-details-review-sidebar">
          {/* A file opened from a link (click-to-open) shows above the categories. */}
          <Present when={openedReadonlyFile()}>
            {opened => (
              <OpenedFileReadonly opened={opened()} onClose={() => setOpenedReadonlyFile(null)} />
            )}
          </Present>
          {/* The right sidebar IS the changes sidebar in the branch scope
                  (Task-Details-Review-Sidebar.md RS-AREQ9..14): AREQs, Spec Changes,
                  Tests, Implementation Details and Code, the last being this
                  session's own diff with Load Full File and the context files. */}
          <ChangesSidebar
            class="min-h-0 flex-1"
            api={changesApi}
            scope={{ kind: 'branch', sessionId: focusedSessionId() ?? taskId() ?? '' }}
            {...(reviewTab ? { initialTab: reviewTab } : {})}
            onOpenSession={id => navigate(`/tasks/${encodeURIComponent(id)}`)}
            onOpenFile={path => openReviewFile(path)}
            renderCode={() => (
              <>
                {/* The Files view: the restored April design (sticky title, the
                      "N files changed" list with its pin, one continuous diff). */}
                <ChangedFilesPanel
                  scroll
                  initialPinned={filesListPinned}
                  class="min-h-0 flex-1"
                  title={promptDisplayTitle(task()?.prompt, `Task ${taskId() ?? ''}`, 80)}
                  {...(focusedSessionStatus() ? { status: focusedSessionStatus()! } : {})}
                  files={filteredModifiedFiles()}
                  diffFor={getDiffForFile}
                  diffStateFor={path => {
                    const state = getDiffStateForFile(path);
                    if (!state) return undefined;
                    return {
                      ...(state.loading ? { loading: true } : {}),
                      ...(state.error ? { error: state.error } : {}),
                    };
                  }}
                  {...(sessionFileBrowsingAvailable()
                    ? { onLoadDiff: requestSessionFileDiff }
                    : {})}
                  {...(!selectedBranchId() ? { onLoadFullFile: handleLoadFullFile } : {})}
                  previewFor={path => filePreviews()[path]}
                  notice={
                    <Show
                      when={filteredModifiedFiles().length === 0 || sessionFilesComparisonNote()}
                    >
                      <p
                        class="px-4 py-2 text-xs"
                        classList={{
                          'text-muted': modifiedFilesEmptyState().tone !== 'warning',
                          'text-status-warning': modifiedFilesEmptyState().tone === 'warning',
                        }}
                        data-testid="changed-files-notice"
                      >
                        {filteredModifiedFiles().length === 0
                          ? modifiedFilesEmptyState().message
                          : sessionFilesComparisonNote()}
                      </p>
                    </Show>
                  }
                />
                <ContextFilesPanel
                  grouped={contextFilesGrouped()}
                  totalCount={contextFilesTotalCount()}
                />
              </>
            )}
          />
        </div>
      )),
    ));

  // The Manager's popup, opened from the live-agents pill's chevron.
  const renderManagerPopup = () => {
    const mgr = managerFollowup.managerAgent();
    if (!mgr) return null;
    return (
      <>
        <ManagerPopupHeader managerAgent={mgr} onClose={() => managerFollowup.closePopup()} />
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
  };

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
        {/* Task detail top bar (TDP-AREQ2, TDP-AREQ5, TDP-AREQ7, TDP-AREQ8, TDP-AREQ9): ONE
            row of controls, every control 28 px tall — the sidebar toggle and the
            menu; the priority light and the single breadcrumb (workspace › task,
            copy branch, milestone progress, live agents); the inbox, the search,
            share and open-in-IDE icons; the files toggle — and the session's
            activity strip as its bottom edge. What is only informational lives in
            the status bar at the bottom of the page (operator, 2026-11-18). The
            bar is the shared `PageTopBar`, which the home page uses too. */}
        <PageTopBar
          testId="task-details-header"
          left={
            <>
              <TaskDetailsSidebarToggleButton
                side="left"
                active={taskDetailsLayout().isTaskListVisible}
                onClick={() => {
                  if (expandedSidebar() === 'left') setExpandedSidebar(null);
                  setTaskListVisible(visible => !visible);
                }}
              />
              <HamburgerMenu sections={menuSections()} isActive={() => false} />
            </>
          }
          crumbs={
            <>
              {/* The workspace switcher is the first crumb (operator, 2026-11-18). */}
              <PageWorkspaceSwitcher
                services={workspaceSwitcher}
                fallbackName={workspaceName()}
                separator
              />
              {/* The crumbs, then their icons. The icons sit outside the nav, which
                  clips sideways to truncate a long title, so that their menus (share,
                  editor, priority) are never cut off at its edge. */}
              <div class="flex min-w-0 flex-1 items-center gap-1">
                <div class="min-w-0">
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
                    trailing={
                      <>
                        <Present when={branchName()}>
                          {branch => (
                            <button
                              type="button"
                              onClick={() => void copyBranchName()}
                              class="hidden h-6 w-6 flex-none items-center justify-center rounded text-muted sm:inline-flex transition-colors hover:bg-surface-hover hover:text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand/60"
                              title={
                                branchCopied() ? `Copied ${branch()}` : `Copy branch: ${branch()}`
                              }
                              aria-label={`Copy branch name ${branch()}`}
                              data-testid="copy-branch-button"
                              data-copied={branchCopied() ? 'true' : undefined}
                            >
                              <Show
                                when={branchCopied()}
                                fallback={
                                  <svg
                                    class="h-3.5 w-3.5"
                                    fill="none"
                                    stroke="currentColor"
                                    viewBox="0 0 24 24"
                                    aria-hidden="true"
                                  >
                                    <path
                                      stroke-linecap="round"
                                      stroke-linejoin="round"
                                      stroke-width="2"
                                      d="M8 16H6a2 2 0 01-2-2V6a2 2 0 012-2h8a2 2 0 012 2v2m-6 12h8a2 2 0 002-2v-8a2 2 0 00-2-2h-8a2 2 0 00-2 2v8a2 2 0 002 2z"
                                    />
                                  </svg>
                                }
                              >
                                <svg
                                  class="h-3.5 w-3.5 text-status-success"
                                  fill="none"
                                  stroke="currentColor"
                                  viewBox="0 0 24 24"
                                  aria-hidden="true"
                                >
                                  <path
                                    stroke-linecap="round"
                                    stroke-linejoin="round"
                                    stroke-width="2"
                                    d="M5 13l4 4L19 7"
                                  />
                                </svg>
                              </Show>
                            </button>
                          )}
                        </Present>
                      </>
                    }
                    leading={
                      <Present when={breadcrumbProgress()}>
                        {progress => (
                          <button
                            type="button"
                            onClick={() => setShowTaskProgress(true)}
                            class="inline-flex h-6 w-6 flex-none items-center justify-center rounded transition-colors hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand/60"
                            title={`${progress().completed} of ${progress().total} milestones${
                              progress().current ? ` · now ${progress().current}` : ''
                            } — milestones and sessions`}
                            aria-label={`${progress().completed} of ${progress().total} milestones. Open the milestones and sessions`}
                            data-testid="breadcrumb-progress"
                          >
                            <ProgressDot
                              tone={progressDotTone(focusedSessionStatus())}
                              fraction={
                                progress().total > 0 ? progress().completed / progress().total : 0
                              }
                              size={12}
                              title={`${progress().completed} of ${progress().total} milestones`}
                              testId="breadcrumb-progress-dot"
                            />
                          </button>
                        )}
                      </Present>
                    }
                  />
                </div>
                {/* Share, Open in IDE and the priority: small icons at the end of
                          the crumbs, beside the copy icon (operator, 2026-11-18). */}
                <div class="flex flex-none items-center" data-testid="breadcrumb-actions">
                  {/* Session-Sharing M7: Share control (mode/scope/TTL + Manage). */}
                  <Show when={focusedSessionId()}>
                    <ShareControl
                      compact
                      small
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
                      variant="icon"
                      small
                      controlId="open-ide-preference-top-bar"
                      taskId={taskId() ?? ''}
                      preferencesClient={api}
                      session={task() ?? null}
                      platformMode={capabilities().mode}
                    />
                  </div>
                  <Present when={focusedSessionId()}>
                    {sessionId => (
                      <TaskPriorityLight
                        compact
                        sessionId={sessionId()}
                        priority={task()?.priority}
                        active={active()}
                        state={priority}
                      />
                    )}
                  </Present>
                </div>
                {/* The live agents after the crumb icons (operator, 2026-11-18). */}
                <Show when={managerFollowup.activeAgents().length > 0}>
                  <ActiveAgentsPill
                    agents={managerFollowup.activeAgents()}
                    {...(managerFollowup.focusedAgentId()
                      ? { focusedAgentId: managerFollowup.focusedAgentId()! }
                      : {})}
                    isManagerPopupOpen={managerFollowup.isPopupOpen()}
                    onFocusAgent={managerFollowup.setFocusedAgentId}
                    onToggleManagerPopup={managerFollowup.togglePopup}
                    onCloseManagerPopup={managerFollowup.closePopup}
                    renderManagerPopup={renderManagerPopup}
                  />
                </Show>
              </div>
            </>
          }
          actions={
            <>
              <InboxNavigation />
              {/* The "Search specs, tasks, sessions…" entry of the April design
                  (⌘K / Ctrl+K); it opens the semantic search panel. */}
              <TopBarSearch
                onOpen={() => setShowSemanticSearch(prev => !prev)}
                disabled={!workspacePath()}
                bindShortcut={active()}
                {...(workspacePath() ? {} : { title: 'No workspace path available' })}
                testId="semantic-search-toggle"
              />
            </>
          }
          right={
            <>
              {/* The Files view at the full width, as the home page's changes
                  sidebar: the diff and the pinned list reflow to the page's width. */}
              <TopBarIconButton
                label="Files at the full width"
                pressed={expandedSidebar() === 'right'}
                testId="task-details-files-fullscreen"
                onClick={() => toggleFilesFullWidth()}
              >
                <svg
                  class="h-4 w-4"
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                  aria-hidden="true"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M4 8V4h4M20 8V4h-4M4 16v4h4M20 16v4h-4"
                  />
                </svg>
              </TopBarIconButton>
              <TaskDetailsSidebarToggleButton
                side="right"
                active={taskDetailsLayout().isFilesVisible}
                onClick={() => {
                  // A hidden sidebar is not at the full width any more.
                  if (expandedSidebar() === 'right') setExpandedSidebar(null);
                  setFilesVisible(visible => !visible);
                }}
              />
            </>
          }
          edge={
            /* TDP-AREQ7: the session timeline, the bottom edge of the top bar. */
            <Present when={activityStrip()}>
              {strip => (
                <div class="hidden px-3 sm:block" data-testid="task-details-activity-strip">
                  <ActivityStrip
                    startMs={strip().startMs}
                    endMs={strip().endMs}
                    idleSpans={strip().idleSpans}
                    events={strip().events}
                    nowMs={Date.now()}
                    live={!focusedSessionIsTerminal()}
                    {...(stripViewingMs() !== undefined ? { viewingMs: stripViewingMs()! } : {})}
                    onLink={followActivityLink}
                    onCreateBranch={event => {
                      if (event.momentId) handleScrubberBranch(event.momentId);
                    }}
                  />
                </div>
              )}
            </Present>
          }
        />

        {/* Spend Circuit-Breakers M5: a session paused by budget shows its
            banner, breakdown, cache countdown and approval actions. */}
        <Show when={focusedSessionStatus() === 'paused_by_budget' && focusedSessionId()} keyed>
          {sessionId => <SessionBudgetPause sessionId={sessionId} />}
        </Show>

        {/* Semantic search panel overlay */}
        <SemanticSearchPanel
          isOpen={showSemanticSearch()}
          onClose={() => setShowSemanticSearch(false)}
          workspacePath={workspacePath()}
          indexStatus={semanticIndexStatus()}
          getSemanticSearchStatus={path => api.getSemanticSearchStatus(path)}
          semanticSearch={request => api.semanticSearch(request)}
        />
        <TaskDetailsShell
          class="flex-1"
          layout={taskDetailsLayout()}
          resizable
          expanded={expandedSidebar()}
          onExpandedChange={setExpandedSidebar}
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
                  {/* M8 — the centre view switch (Rich Text | Terminal | LLM Traffic;
                      the operator renamed Activity to Rich Text, 2026-11-18; the id
                      stays `activity`) and, right-aligned on the same line, the
                      downloads of what is shown: the conversation as Markdown / HTML
                      (/ PDF) in the Rich Text view,
                      the terminal's text in the Terminal view (operator, 2026-11-18). */}
                  <div
                    class="flex h-9 min-w-0 flex-none items-center gap-2 border-b border-bdr bg-surface-card px-2"
                    data-testid="center-view-bar"
                  >
                    <div class="flex flex-none items-center gap-0.5 rounded-md border border-bdr-subtle bg-surface-page/70 p-0.5">
                      <div
                        class="flex items-center gap-0.5"
                        role="tablist"
                        aria-label="Center panel view"
                        data-testid="center-view-tabs"
                      >
                        <button
                          type="button"
                          role="tab"
                          aria-selected={centerView() === 'activity'}
                          data-testid="center-view-tab-activity"
                          title="Rich Text: the conversation and the agent's activity, rendered"
                          onClick={() => switchCenterView('activity')}
                          class={`${CENTER_TAB_CLASS} ${
                            centerView() === 'activity' ? CENTER_TAB_SELECTED : CENTER_TAB_IDLE
                          }`}
                        >
                          Rich Text
                        </button>
                        <button
                          type="button"
                          role="tab"
                          aria-selected={centerView() === 'terminal'}
                          data-testid="center-view-tab-terminal"
                          onClick={() => switchCenterView('terminal')}
                          class={`${CENTER_TAB_CLASS} ${
                            centerView() === 'terminal' ? CENTER_TAB_SELECTED : CENTER_TAB_IDLE
                          }`}
                        >
                          Terminal
                        </button>
                      </div>
                      {/* The session's LLM traffic (specs/LLM-Traffic-Visualizer.md); gray,
                          with the reason, when there is none (specs/LLM-Traffic-Sources.md). */}
                      <Present when={focusedSessionId()}>
                        {sessionId => (
                          <LlmTrafficTab
                            sessionId={sessionId()}
                            loadAvailability={loadLlmTrafficAvailability}
                            class={`${CENTER_TAB_CLASS} ${CENTER_TAB_IDLE}`}
                          />
                        )}
                      </Present>
                    </div>
                    <Show when={centerView() === 'terminal' && !terminalEnded()}>
                      <button
                        type="button"
                        aria-pressed={terminalWatchOnly()}
                        data-testid="terminal-watch-only-toggle"
                        title="Watch the terminal without typing into it"
                        onClick={() => setTerminalWatchOnly(value => !value)}
                        class={`flex-none rounded px-2 py-1 text-xs font-medium transition-colors ${
                          terminalWatchOnly()
                            ? 'bg-amber-500/15 text-amber-300'
                            : 'text-secondary hover:text-primary'
                        }`}
                      >
                        Watch only
                      </button>
                    </Show>
                    <div
                      class="ml-auto hidden min-w-0 items-center gap-0.5 sm:flex"
                      data-testid="conversation-export-actions"
                    >
                      <Show when={exportError()}>
                        <span
                          class="mr-1 min-w-0 truncate text-xs text-status-error"
                          title={exportError()!}
                          data-testid="conversation-export-error"
                        >
                          {exportError()}
                        </span>
                      </Show>
                      <span class="mr-0.5 flex-none text-[11px] text-muted">Download</span>
                      <Show
                        when={centerView() === 'terminal'}
                        fallback={
                          <>
                            <ExportButton
                              label="Markdown"
                              title="Download the conversation as Markdown"
                              testId="export-markdown-button"
                              busy={exportingFormat() === 'markdown'}
                              disabled={!focusedSessionId() || exportingFormat() != null}
                              onClick={() => void handleConversationExport('markdown')}
                            />
                            <ExportButton
                              label="HTML"
                              title="Download the conversation as HTML"
                              testId="export-html-button"
                              busy={exportingFormat() === 'html'}
                              disabled={!focusedSessionId() || exportingFormat() != null}
                              onClick={() => void handleConversationExport('html')}
                            />
                            <Show when={capabilities().pdfExport}>
                              <ExportButton
                                label="PDF"
                                title="Download the conversation as PDF"
                                testId="export-pdf-button"
                                busy={exportingFormat() === 'pdf'}
                                disabled={!focusedSessionId() || exportingFormat() != null}
                                onClick={() => void handleConversationExport('pdf')}
                              />
                            </Show>
                          </>
                        }
                      >
                        <ExportButton
                          label="Text"
                          title="Download the terminal's text (scrollback and screen) as .txt"
                          testId="export-txt-button"
                          busy={exportingFormat() === 'txt'}
                          disabled={!focusedSessionId() || exportingFormat() != null}
                          onClick={() => void handleTerminalTextExport()}
                        />
                      </Show>
                    </div>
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
          files={reviewSidebar()}
        />

        {/* The page status bar: ONE line of what is informational about the
            focused session (operator, 2026-11-18). Left: its handle, upgrade
            state and where it stands in the inbox, and the session and branch
            selectors; right: its health (only when there is something to say),
            feedback, cost and context. The agent is the chat's avatars, the
            priority the breadcrumb's light and the editor the Open in IDE
            icon's own choice; the starting point is not shown ("technical
            information that's not that relevant"). */}
        <Show when={task()}>
          <PageStatusBar
            testId="task-details-status-bar"
            label="Session status"
            start={
              <>
                {/* WSID-AREQ1: the handle the server sent. */}
                <Show when={focusedSessionHandle()}>
                  {handle => <SessionHandleChip handle={handle()} />}
                </Show>
                {/* Live Upgrades: the upgrade state and `reconnecting`, as the
                    session list shows them. */}
                <SessionUpgradeBadges state={upgradeState()} class="text-[11px]" />
                {/* Inbox Prioritization M5: the session's warmth and its inbox
                    explanation while it waits (the breadcrumb's light sets its priority). */}
                <Show when={focusedSessionId()} keyed>
                  {sessionId => (
                    <>
                      <InboxItemStrip
                        variant="inline"
                        sessionId={sessionId}
                        cacheWarmth={task()?.cacheWarmth}
                        active={active()}
                      />
                    </>
                  )}
                </Show>
                <Show when={sessionOptions().length > 1}>
                  <StatusBarDivider />
                  <select
                    class="h-5 max-w-56 truncate rounded border border-bdr bg-surface-page px-1 text-[11px] text-secondary focus:border-brand/50 focus:outline-none"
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
                    class="h-5 max-w-48 truncate rounded border border-bdr bg-surface-page px-1 text-[11px] text-secondary focus:border-brand/50 focus:outline-none"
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
              </>
            }
            end={
              <>
                {/* Session-Analytics M4: halts prevented and snapshots recorded, each
                    only when there is one. Halts deep-link to Session Analytics;
                    changes open the Snapshot Browser. */}
                <Show when={healthChips()}>
                  <TaskHealthChips
                    chips={healthChips()!}
                    onActivate={handleHealthChipActivate}
                    hideEmpty
                  />
                </Show>
                <Show when={pendingFeedbackCount() > 0}>
                  <FeedbackBadge
                    pendingCount={pendingFeedbackCount()}
                    onClick={() => setShowFeedbackPanel(!showFeedbackPanel())}
                  />
                </Show>
                <ContextReconstructionHint
                  hint={contextReconstructionHint()}
                  class="max-w-[20rem] flex-none"
                />
                <Show when={semanticIndexStatus()?.exists}>
                  <span class={STATUS_BAR_CHIP_CLASS} data-testid="semantic-index-badge">
                    {semanticIndexStatus()!.documentCount ?? 0} docs
                  </span>
                </Show>
                {/* WPAR-AREQ1, WPAR-AREQ2: cost, spending rate and context. Each opens
                    its popup (upward, from here); none shows without a usage source. */}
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
              </>
            }
          />
        </Show>

        {/* The breadcrumb's progress opens the milestones and the sessions (the
            April design's TaskProgressViewer). */}
        <TaskProgressViewer
          isOpen={showTaskProgress()}
          onClose={() => setShowTaskProgress(false)}
          taskName={promptDisplayTitle(task()?.prompt, 'Task', 80)}
          milestones={progressMilestones()}
          {...(milestoneProgress().files[0]?.currentMilestone
            ? { currentMilestone: milestoneProgress().files[0]!.currentMilestone! }
            : {})}
          sessions={sessionInfos()}
          currentSessionId={focusedSessionId() ?? ''}
          onNavigate={id => {
            setShowTaskProgress(false);
            navigate(`/tasks/${encodeURIComponent(id)}`);
          }}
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
