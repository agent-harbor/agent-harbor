/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task details page View (WTA-AREQ3 and WTA-AREQ8): the page's markup,
 * rendered from a `TaskDetailsPageVM`. The production route and the Storybook
 * page stories render this same component. Extracted mechanically from the
 * route component.
 */

import { ModelSwitchDialog } from '../../components/task-details/ModelSwitchDialog';
import { formatAttachmentSize } from './composer-attachments';
import { Present } from '@agent-harbor/webui-shared/components/common/Present';
import { answerOwnedQuestion, sessionClosedToAnswers } from '../../lib/answer-owned-question';
import { StepUpPrompt } from '../../components/data-access/StepUpPrompt';
import {
  Show,
  For,
  createEffect,
  createMemo,
  createSignal,
  getOwner,
  on,
  onCleanup,
  runWithOwner,
  untrack,
  type JSX,
} from 'solid-js';
import {
  sessionFsSnapshotsToBrowserSnapshots,
  sessionFsSnapshotsToProviderStatus,
  agentHarborFsBranchesToBrowserBranches,
} from '@agent-harbor/webui-shared/viewmodel/snapshot-vm';
import { OpenedFileReadonly } from '../../components/task-details/OpenedFileReadonly';
import { ChangesSidebar } from '../../components/changes-sidebar/ChangesSidebar';
import { ChangedFilesPanel } from '../../components/changes-sidebar/ChangedFilesPanel';
import { ActivityFeed, type ForkSlot } from '../../components/task-details/ActivityFeed';
import { Relocatable } from './Relocatable';
import { GuiStyleMenuButton } from '../../components/task-details/GuiStyleControl';
import { StartingPointCard } from '@agent-harbor/webui-shared/components/task-details/cards/StartingPointCard';
import { ContractionPanel } from '@agent-harbor/webui-shared/components/task-details/cards/ContractionPanel';
import { TerminalPanel } from '../../components/task-details/TerminalPanel';
import { SessionViewer, hiddenWhen } from '../../components/task-details/SessionViewer';
import { EmbeddedSessionView } from '../../components/task-details/EmbeddedSessionView';
import {
  inboxItemForQuestion,
  originalQuestionOf,
  shownTranscript,
  terminalPlace,
  type ManagerQuestionState,
  type PairedTranscript,
  type SessionViewKind,
} from '../../viewmodel/reframed-question-vm';
import type { FeedbackResponseItem, SessionStatus } from '@agent-harbor/rest-client';
import { Switch } from '@agent-harbor/webui-shared/components/common/Switch';
import { LlmTrafficPanel } from '../../components/llm-traffic/LlmTrafficPanel';
import {
  API_EQUIVALENT_LABEL,
  API_EQUIVALENT_TOOLTIP,
  withoutByModel,
} from '@agent-harbor/webui-shared/viewmodel/status-chips-vm';
import { questionForInboxItem } from '@agent-harbor/webui-shared/viewmodel/feedback-question-vm';
import { useInbox } from '../../contexts/InboxContext';
import { InboxItemStrip } from '../../components/task-details/InboxItemStrip';
import { SessionBudgetPause } from '../../components/task-details/SessionBudgetPause';
import {
  TaskPriorityLight,
  createSessionPriority,
} from '../../components/task-details/TaskPriorityLight';
import { TaskProgressViewer } from '@agent-harbor/webui-shared/components/task-details/TaskProgressViewer';
import {
  PageTopBar,
  TopBarSearch,
} from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import {
  PageStatusBar,
  StatusBarDivider,
} from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';
import { LlmTrafficTab } from './LlmTrafficTab';
import { HamburgerMenu } from '../../components/layout/HamburgerMenu';
import { SessionHandleChip } from '@agent-harbor/webui-shared/components/task-details/SessionHandleChip';
import { StatusRowChips } from '@agent-harbor/webui-shared/components/task-details/StatusRowChips';
import { barIconButtonClass } from '@agent-harbor/webui-shared/components/task-details/bar-icon-button';
import { StatusBarInbox } from '../../components/common/InboxNavigation';
import { InstructionsCard } from '@agent-harbor/webui-shared/components/task-details/InstructionsCard';
import { OpenQuestions } from '../../components/task-details/OpenQuestions';
import { ContextFilesPanel } from '@agent-harbor/webui-shared/components/task-details/ContextFilesPanel';
import {
  ActiveAgentsPill,
  SessionBreadcrumbs,
} from '@agent-harbor/webui-shared/components/task-details/SessionBreadcrumbs';
import {
  ProgressDot,
  progressDotTone,
} from '@agent-harbor/webui-shared/components/task-details/ProgressDot';
import { ShareControl } from '@agent-harbor/webui-shared/components/task-details/ShareControl';
import { PageWorkspaceSwitcher } from '../../components/layout/PageWorkspaceSwitcher';
import { ManagerPopupHeader } from '../../components/task-details/ManagerPopupHeader';
import { ActivityStrip } from '@agent-harbor/webui-shared/components/task-details/ActivityStrip';
import { TerminalSeekPreview } from '../../components/task-details/TerminalSeekPreview';
import { LATEST_MOMENT_MS } from '@agent-harbor/webui-shared/lib/terminal-keyframes';
import { isVerbosityKey, nextVerbosity } from '../../components/task-details/VerbosityControl';
import {
  readVerbositySetting,
  saveVerbositySetting,
} from '@agent-harbor/webui-shared/lib/ui-settings';
import type { Verbosity } from '@agent-harbor/webui-shared/lib/activity-presentation';
import { OpenInIdeButton } from '../../components/task-details/OpenInIdeButton';
import { SnapshotBrowser } from '@agent-harbor/webui-shared/components/task-details/SnapshotBrowser';
import { TaskHealthChips } from '@agent-harbor/webui-shared/components/task-details/TaskHealthChips';
import { ContextReconstructionHint } from '@agent-harbor/webui-shared/components/task-details/ContextReconstructionHint';
import { SessionUpgradeBadges } from '@agent-harbor/webui-shared/components/common/SessionUpgradeBadges';
import {
  TaskDetailsShell,
  TaskDetailsSidebarToggleButton,
} from '@agent-harbor/webui-shared/components/task-details/TaskDetailsShell';
import { ConversationFeed } from '../../components/task-details/ConversationFeed';
import type { ConversationTurnLike } from '../../lib/conversation-events';
import { WorkspaceSidebar } from '../../components/sidebar/WorkspaceSidebar';
import { SudoApprovalCard } from '@agent-harbor/webui-shared/components/task-details/cards/SudoApprovalCard';
import { DomainApprovalCard } from '@agent-harbor/webui-shared/components/task-details/cards/DomainApprovalCard';
import { SuggestionCard } from '@agent-harbor/webui-shared/components/task-details/cards/SuggestionCard';
import { ApprovalRequestCard } from '@agent-harbor/webui-shared/components/task-details/cards/ApprovalRequestCard';
import { LoginRequiredCard } from '@agent-harbor/webui-shared/components/task-details/cards/LoginRequiredCard';
import { promptDisplayTitle } from '@agent-harbor/webui-shared/viewmodel/session-card-vm';
import { forkDisplayTitle } from '../../viewmodel/fork-title';
import { buildTaskDetailsSessionOptionLabel } from '../../viewmodel/task-details-route-breadcrumbs-vm';
import type { ChatHistorySessionDetailDto } from './history-types';
import type { TaskDetailsPageVM } from './task-details-page-vm';
import { modelLabel, modelTooltip } from '@agent-harbor/webui-shared/lib/model-display-name';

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

/** A tab of the centre's view switch: a segment of the shared segmented control. */
const CENTER_TAB_CLASS = 'segmented-item';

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
      class="inline-flex h-7 flex-none items-center gap-1 rounded-md px-2 text-xs text-secondary transition-colors duration-fast hover:bg-surface-hover hover:text-brand focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand/60 disabled:cursor-not-allowed disabled:opacity-50"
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
  turns: readonly ConversationTurnLike[];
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
              <span class="chip chip-brand" data-testid="chat-session-provider-badge">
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
                  title={modelTooltip(props.detail.model)}
                >
                  {modelLabel(props.detail.model)}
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
          </div>
        </div>
      </div>

      {/* The chat's turns drawn by the agent activity feed (activity-feed.md): one renderer. */}
      <ConversationFeed
        conversationId={props.detail.id}
        turns={props.turns}
        class="min-h-0 flex-1"
      />
    </div>
  );
}

export function TaskDetailsPageView(props: { vm: TaskDetailsPageVM }) {
  const {
    api,
    answerQuestion,
    sidebar,
    menuSections,
    workspaceSwitcher,
    expandedSidebar,
    setExpandedSidebar,
    filesListPinned,
    events,
    activeChatSession,
    activeChatTurns,
    branchOptions,
    forkTitleName,
    capabilities,
    centerView,
    createTerminalEventSource,
    createTerminalSocket,
    rawLlm,
    rawLlmOpened,
    showMomentIn,
    openInRawLlm,
    clientMounted,
    contextFilesGrouped,
    contextFilesTotalCount,
    contextReconstructionHint,
    startingPointEvent,
    contractionPanel,
    domainApprovals,
    exportError,
    exportingFormat,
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
    feedbackError,
    feedbackRetrying,
    retryFeedbackRespond,
    handleHealthChipActivate,
    handleLoadFullFile,
    handleOpenFileLink,
    searchCompletions,
    openSearchCompletion,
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
    cancelPendingBranch,
    pendingForkCardId,
    healthChips,
    historyStepUp,
    initialActivityEvents,
    initialActivityEventsOwnerSessionId,
    approvalRequests,
    loginRequests,
    managerFollowup,
    composerAutocomplete,
    managerAutocomplete,
    milestoneProgress,
    modifiedFilesEmptyState,
    navigate,
    openedReadonlyFile,
    pendingBranchPoint,
    promptSubmissionState,
    recordedChanges,
    refetchSessionFsSnapshots,
    requestSessionFileDiff,
    selectedBranchId,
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
    setOpenFeedbackId,
    composer,
    modelSwitch,
    usagePopup,
    setShowSnapshotBrowser,
    setStreamTerminalSessionId,
    setTaskListVisible,
    hideSidebar,
    sidebarsFit,
    setTerminalGrid,
    setTerminalWatchOnly,
    sharingPolicy,
    openFeedbackId,
    focusedFeedbackRequests,
    feedbackRequestAsker,
    managerComposing,
    managerProposal,
    stopManagerComposing,
    openTerminal,
    openRawLlm,
    showSnapshotBrowser,
    statusChips,
    contextBreakdown,
    accountPopup,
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
    scrubMode,
    setScrubMode,
    scrub,
    viewMoment,
    backToLive,
    terminalKeyframes,
    timelineSeek,
    upgradeState,
    workspaceName,
    workspacePath,
    branchName,
    branchCopy,
    copyBranchName,
    canCopyBranch,
    agentName,
    agentModel,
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
            active={() => active()}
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
                  title={forkDisplayTitle(
                    promptDisplayTitle(task()?.prompt, `Task ${taskId() ?? ''}`, 80),
                    forkTitleName(),
                  )}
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
                          'text-status-warning-text': modifiedFilesEmptyState().tone === 'warning',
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
            placeholder="Message the Manager: @ a file, / a command or workflow"
            {...(managerAutocomplete ? { autocomplete: managerAutocomplete } : {})}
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
            <div class="mt-1 px-1 text-[10px] text-status-error-text">
              Failed to send: {managerFollowup.lastError()}
            </div>
          </Show>
        </div>
      </>
    );
  };

  // When the inbox's Prev or Next lands on one of this page's questions, its
  // row opens and the strip pages to it (TDP-AREQ22). Once per item landed on:
  // the questions may arrive after the page.
  const inbox = useInbox();
  //
  // Its form takes the focus on its first control (TDP-AREQ26 "The form
  // first"). A Manager's reframed question stands in its original's place in
  // the inbox, so landing on the original's item opens the reframed question.
  let landedOn: string | null = null;
  const [focusFormOf, setFocusFormOf] = createSignal<string | null>(null);
  createEffect(() => {
    const item = inbox?.current();
    if (!item || !active() || !inbox?.arrivedByNavigation()) return;
    if (landedOn === item.id) return;
    const questions = focusedFeedbackRequests();
    const question =
      questions.find(candidate => candidate.reframes?.inboxItemId === item.id)?.id ??
      questionForInboxItem(item, questions);
    if (!question) return;
    landedOn = item.id;
    setOpenFeedbackId(question);
    setFocusFormOf(question);
  });

  // ── A Manager's reframed question (TDP-AREQ26) ──────────────────────────
  // The reframed question shown: the open one, else the one the inbox stands on.
  const reframedShown = createMemo((): FeedbackResponseItem | undefined => {
    const questions = focusedFeedbackRequests();
    const open = questions.find(question => question.id === openFeedbackId());
    if (open) return open.reframes ? open : undefined;
    const item = inbox?.current();
    if (!item) return undefined;
    return questions.find(question => question.reframes?.inboxItemId === item.id);
  });
  // The inbox item a reframed question stands for (its original's).
  const reframedItem = (reframed: FeedbackResponseItem) =>
    (inbox?.items() ?? []).find(
      item =>
        item.id === reframed.reframes?.inboxItemId ||
        item.requestId === reframed.id ||
        item.id === reframed.id,
    );
  // An async request's agent has likely moved on: the form shows its history.
  const reframedIsAsync = (reframed: FeedbackResponseItem) =>
    reframedItem(reframed)?.kind === 'async_feedback';
  // When the agent asked: the original request's creation, else its item's entry.
  const askedAt = (reframed: FeedbackResponseItem): string =>
    originalQuestionOf(reframed, focusedFeedbackRequests())?.createdAt ??
    reframedItem(reframed)?.enteredAt ??
    reframed.createdAt;
  const askerLabel = (reframed: FeedbackResponseItem): string => {
    const original = originalQuestionOf(reframed, focusedFeedbackRequests());
    const askerId = reframed.reframes?.sessionId ?? reframed.sessionId;
    return feedbackRequestAsker(
      original ?? { ...reframed, ...(askerId !== undefined ? { sessionId: askerId } : {}) },
    );
  };
  // The embedded view reports whether it is shown (not collapsed to its row).
  const [embeddedShown, setEmbeddedShown] = createSignal(false);
  const embeddedOpen = () => {
    const reframed = reframedShown();
    return !!reframed && openFeedbackId() === reframed.id && embeddedShown();
  };
  // The embedded view opens on the view the operator last used, the GUI first.
  const [embeddedView, setEmbeddedView] = createSignal<SessionViewKind>('activity');
  // The top bar's pair: the operator's pick, until the form opens or closes.
  const [transcriptChoice, setTranscriptChoice] = createSignal<PairedTranscript | null>(null);
  createEffect(
    on(
      () => [reframedShown()?.id, embeddedOpen()] as const,
      () => setTranscriptChoice(null),
      { defer: true },
    ),
  );
  const pairedTranscript = () =>
    shownTranscript({ embeddedViewOpen: embeddedOpen(), choice: transcriptChoice() });
  const managerTranscriptShown = () => !!reframedShown() && pairedTranscript() === 'manager';
  // The asking session's one terminal moves into the form while its embedded
  // view shows the live TUI of the session this column holds.
  const [embeddedTerminalSlot, setEmbeddedTerminalSlot] = createSignal<HTMLElement>();
  const terminalInForm = () => {
    const reframed = reframedShown();
    return (
      !!reframed &&
      !reframedIsAsync(reframed) &&
      reframed.reframes?.sessionId === focusedSessionId() &&
      terminalPlace({ embeddedViewOpen: embeddedOpen(), embeddedView: embeddedView() }) === 'form'
    );
  };
  // The embedded view's terminal and LLM views use the page's: mount them.
  createEffect(() => {
    if (!embeddedOpen()) return;
    if (embeddedView() === 'terminal') openTerminal();
    if (embeddedView() === 'raw-llm') openRawLlm();
  });
  const sessionStatusOf = (id: string): SessionStatus =>
    ((sessionOptions().find(session => session.id === id)?.status as SessionStatus | undefined) ??
      (id === focusedSessionId() ? focusedSessionStatus() : undefined) ??
      'running') as SessionStatus;
  // What the Manager did with each question, from the inbox's audit, and what
  // this page knows of a fork composing for it.
  const managerState = (item: FeedbackResponseItem): ManagerQuestionState | undefined => {
    const disposition = inboxItemForQuestion(item.id, inbox?.items() ?? [])?.managerDisposition;
    const composing = managerComposing()[item.id] !== undefined;
    const proposal = managerProposal(item.id);
    const reframedBy = focusedFeedbackRequests().some(
      question =>
        question.reframes &&
        originalQuestionOf(question, focusedFeedbackRequests())?.id === item.id,
    );
    if (!disposition && !composing && proposal === undefined && !reframedBy) return undefined;
    return {
      ...(disposition ? { disposition } : {}),
      ...(composing ? { composing } : {}),
      ...(proposal !== undefined ? { proposal } : {}),
      ...(reframedBy ? { reframedBy } : {}),
    };
  };
  // "Ask the agent's question instead": the original's form, in its place.
  // Ending the Manager's ownership on the server is not wired yet (the API
  // names no call for it).
  const askOriginal = (reframed: FeedbackResponseItem) => {
    const original = originalQuestionOf(reframed, focusedFeedbackRequests());
    setOpenFeedbackId(original?.id ?? null);
    if (original) setFocusFormOf(original.id);
  };
  // The asking session's view inside the reframed question's form. Built once
  // per form (the caller does not track it): what it shows follows the
  // question through its own reactive props, so a refresh of the question
  // list never remounts the feed or the terminal's slot.
  const embeddedSessionView = (reframed: () => FeedbackResponseItem) => {
    const askerId = () => reframed().reframes?.sessionId ?? '';
    const asked = () => askedAt(reframed());
    const momentMs = () => {
      const at = Date.parse(asked());
      return Number.isFinite(at) ? at : undefined;
    };
    const isAsync = () => reframedIsAsync(reframed());
    const ownSession = () => askerId() === focusedSessionId();
    return (
      <EmbeddedSessionView
        sessionLabel={askerLabel(reframed())}
        view={embeddedView()}
        onView={setEmbeddedView}
        onShownChange={setEmbeddedShown}
        historyFrom={isAsync() ? asked() : undefined}
        activity={
          <ActivityFeed
            agentName={ownSession() ? agentName() : askerLabel(reframed())}
            sessionId={askerId()}
            subscribeToSessionEvents={events}
            sessionStatus={sessionStatusOf(askerId())}
            initialEvents={() => (ownSession() ? initialActivityEvents() : [])}
            initialEventsOwnerSessionId={() =>
              ownSession() ? initialActivityEventsOwnerSessionId() : undefined
            }
            class="min-h-0 flex-1"
            onOpenFileLink={handleOpenFileLink}
            verbosity={verbosity()}
            // Scrolled to the asking question; an async request's history
            // starts there.
            focusTimestampMs={momentMs()}
          />
        }
        terminal={
          <Show
            when={isAsync()}
            fallback={
              <div
                ref={setEmbeddedTerminalSlot}
                class="h-full min-h-0"
                data-testid="embedded-terminal-slot"
              />
            }
          >
            {/* An async request: the terminal as it was when it was asked. */}
            <Show
              when={momentMs() !== undefined && terminalKeyframes()}
              fallback={
                <p class="m-0 px-3 py-2 text-xs text-secondary">
                  No terminal history for this session.
                </p>
              }
            >
              {client => <TerminalSeekPreview atMs={momentMs()!} load={ms => client().at(ms)} />}
            </Show>
          </Show>
        }
        llm={
          <LlmTrafficPanel
            vm={rawLlm}
            onGui={() => setEmbeddedView('activity')}
            onTui={() => setEmbeddedView('terminal')}
          />
        }
      />
    );
  };
  // The top bar's pair while a reframed question is shown.
  const managerAskerPair = () => {
    const reframed = reframedShown();
    const askerId = reframed?.reframes?.sessionId;
    if (!reframed || !askerId) return undefined;
    const agent = managerFollowup.activeAgents().find(candidate => candidate.id === askerId);
    return {
      askerId,
      askerLabel: askerLabel(reframed),
      askerRole: agent?.role ?? ('implementation' as const),
      selected: pairedTranscript(),
      onSelect: (side: PairedTranscript) => setTranscriptChoice(side),
    };
  };

  // Choosing the Terminal view moves the focus into the terminal, whose own
  // input box takes the operator's typing (the operator, 2026-11-19).
  let terminalHost: HTMLDivElement | undefined;
  // The top bar pie's box: the progress popup's anchor.
  let progressAnchor: HTMLDivElement | undefined;
  createEffect(
    on(
      centerView,
      view => {
        if (view !== 'terminal' || !active()) return;
        queueMicrotask(() =>
          terminalHost
            ?.querySelector<HTMLElement>('textarea, [contenteditable="true"], [tabindex]')
            ?.focus(),
        );
      },
      { defer: true },
    ),
  );

  // The centre's bottom dock (request cards, composer): an open question's
  // form stops above it (QuestionStrip `bottomEdge`).
  const [centerDock, setCenterDock] = createSignal<HTMLDivElement>();

  // The inline fork composer (TDP-AREQ7, CARD-36, FST-B-57; the operator,
  // 2026-11-25: "clicking fork here was supposed to move the insturction card
  // to the position where the fork starts"). While a fork is pending at a
  // feed row and the feed is shown, the one Instructions Card stands in the
  // feed's slot at the fork point (moved, not remounted: the draft, the
  // attachments and the caret come along); otherwise it is docked at the
  // bottom. The bottom slot is left empty: the card is always on screen
  // (inline, or stuck to an edge of the feed), so a "composing above" bar
  // there would only repeat it.
  const [forkSlot, setForkSlot] = createSignal<ForkSlot | null>(null);
  const inlineFork = () =>
    centerView() === 'activity' && pendingBranchPoint() !== null ? forkSlot() : null;
  // Its moves, said politely (the card's place is otherwise only seen).
  const [forkAnnouncement, setForkAnnouncement] = createSignal('');
  createEffect(
    on(
      inlineFork,
      (slot, previous) => {
        if (slot) setForkAnnouncement(`Composing a fork from ${slot.at}`);
        else if (previous)
          setForkAnnouncement(
            pendingBranchPoint() === null
              ? 'Fork cancelled: the composer is back at the bottom'
              : 'The fork composer is at the bottom',
          );
      },
      { defer: true },
    ),
  );

  // The activity feed's verbosity (AFP-AREQ4): the user's setting
  // (`ui.activity.verbosity`); the knob's change holds for this session's view
  // until another session is shown, unless it is saved.
  const [savedVerbosity, setSavedVerbosity] = createSignal<Verbosity>(readVerbositySetting());
  const [verbosity, setVerbosity] = createSignal<Verbosity>(savedVerbosity());
  createEffect(on(focusedSessionId, () => setVerbosity(untrack(savedVerbosity)), { defer: true }));
  // A seek's way back (TDP-AREQ7): End returns to live, outside text fields.
  createEffect(() => {
    if (!active()) return;
    const onEnd = (event: KeyboardEvent) => {
      if (event.key !== 'End' || timelineFocusMoment() === undefined) return;
      const target = event.target as HTMLElement | null;
      if (target?.closest('input, textarea, [contenteditable="true"], .xterm')) return;
      backToLive();
    };
    document.addEventListener('keydown', onEnd);
    onCleanup(() => document.removeEventListener('keydown', onEnd));
  });
  createEffect(() => {
    if (!active()) return;
    const onKey = (event: KeyboardEvent) => {
      if (!isVerbosityKey(event) || centerView() !== 'activity') return;
      event.preventDefault();
      setVerbosity(level => nextVerbosity(level));
    };
    document.addEventListener('keydown', onKey);
    onCleanup(() => document.removeEventListener('keydown', onKey));
  });

  // The centre's view switch (Rich Text | Terminal | LLM Traffic; the operator
  // renamed Activity to Rich Text, 2026-11-18; the id stays `activity`): the left
  // end of the instructions card's bottom row (the operator, 2026-11-19).
  const viewSwitch = () => (
    <div class="flex flex-none items-center gap-1" data-testid="center-view-switch">
      <div class="segmented flex-none">
        <div
          class="flex items-stretch gap-0.5"
          role="tablist"
          aria-label="Center panel view"
          data-testid="center-view-tabs"
        >
          {/* GUI and its GUI style (activity-feed-gui.md FST-B-25), `[[E] GUI]`:
              the style box in front of "GUI" opens the style menu; "GUI"
              itself switches views. */}
          <span
            class={`${CENTER_TAB_CLASS} gap-0 p-0`}
            data-selected={centerView() === 'activity'}
            role="presentation"
          >
            <GuiStyleMenuButton
              level={verbosity()}
              saved={savedVerbosity()}
              onChange={setVerbosity}
              onSave={() => {
                saveVerbositySetting(verbosity());
                setSavedVerbosity(verbosity());
              }}
              guiShown={centerView() === 'activity'}
              onShowGui={() => switchCenterView('activity')}
            />
            <button
              type="button"
              role="tab"
              aria-selected={centerView() === 'activity'}
              data-testid="center-view-tab-activity"
              title="GUI: the conversation and the agent's activity, rendered"
              onClick={() => switchCenterView('activity')}
              class="self-stretch py-0.5 pl-1 pr-2.5"
            >
              GUI
            </button>
          </span>
          <button
            type="button"
            role="tab"
            aria-selected={centerView() === 'terminal'}
            data-testid="center-view-tab-terminal"
            title="TUI: the agent's own terminal interface"
            onClick={() => switchCenterView('terminal')}
            class={CENTER_TAB_CLASS}
          >
            TUI
          </button>
          {/* The session's LLM traffic (specs/LLM-Traffic-Visualizer.md); gray,
              with the reason, when there is none (specs/LLM-Traffic-Sources.md). */}
          <Present when={focusedSessionId()}>
            {sessionId => (
              <LlmTrafficTab
                sessionId={sessionId()}
                loadAvailability={loadLlmTrafficAvailability}
                selected={centerView() === 'raw-llm'}
                onSelect={() => switchCenterView('raw-llm')}
                class={CENTER_TAB_CLASS}
              />
            )}
          </Present>
        </div>
      </div>
    </div>
  );
  // Watch only, in the Terminal view: in the place of the composer's buttons
  // at the right end of the instructions card's bottom row (the operator,
  // 2026-11-19: "The 'watch only' button can be placed in the place of the
  // instruction card buttons in TUI mode").
  const watchOnlyToggle = () => (
    <Show when={centerView() === 'terminal' && !terminalEnded()}>
      {/* A state with its switch (CARD-25, VIEW-8): the label names the mode,
          the shared Switch shows whether it is on, and the strip above the
          terminal explains it while it is. */}
      <label
        class="flex h-7 flex-none cursor-pointer items-center gap-2 text-xs text-secondary"
        title="Watch the terminal without typing into it"
      >
        Watch only
        <Switch
          checked={terminalWatchOnly()}
          onChange={setTerminalWatchOnly}
          label="Watch only"
          testId="terminal-watch-only-toggle"
        />
      </label>
    </Show>
  );
  // The downloads of what the centre shows, in the Share popup's Download
  // section (the operator, 2026-11-19): the conversation as Markdown / HTML
  // (/ PDF) in the Rich Text view, the terminal's text in the Terminal view.
  const downloads = () => (
    <div
      class="flex min-w-0 flex-wrap items-center gap-0.5"
      data-testid="conversation-export-actions"
    >
      <Show when={exportError()}>
        <span
          class="mr-1 min-w-0 truncate text-xs text-status-error-text"
          title={exportError()!}
          data-testid="conversation-export-error"
        >
          {exportError()}
        </span>
      </Show>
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
  );
  // The bottom row's centre group (the operator, 2026-11-19), in the TUI
  // session viewer's order: model · spend · context · halts prevented ·
  // changes recorded. One rounded chip "[model | $spent | $rate/h | ◔]", then
  // "[N halts prevented]" and "[N changes recorded · S]". The model opens
  // the model dialog; the spend and its rate the cost popup, with the spend
  // per model and the sub-agents'; the pie the context popup (its figure is
  // its tooltip). As the card narrows the changes recorded go first, then the
  // halts, the rate and the whole group (container queries on the card).
  // The model chip: the model dialog is anchored to it. The chip's JSX may be
  // built more than once (props read twice), so the anchor is the one on screen.
  const modelChips = new Set<HTMLButtonElement>();
  const modelChip = () =>
    [...modelChips].find(chip => chip.isConnected && chip.getClientRects().length > 0);
  const modelSegment = () => {
    const current = () => modelSwitch.currentModel()?.id ?? agentModel();
    const name = () => modelLabel(current()) || agentName();
    return (
      <Show
        when={modelSwitch.available()}
        fallback={
          <span
            class="inline-flex min-w-0 shrink items-center px-2 text-xs text-secondary"
            data-testid="usage-model"
            title={modelTooltip(current())}
          >
            <span class="truncate">{name()}</span>
          </span>
        }
      >
        <button
          type="button"
          class="inline-flex min-w-0 max-w-40 shrink items-center px-2 text-xs text-secondary transition-colors hover:bg-surface-hover hover:text-heading focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-brand-primary"
          title={`Model: ${name()}${current() ? ` (${current()})` : ''}. Change the session's model`}
          aria-haspopup="dialog"
          aria-expanded={modelSwitch.open()}
          data-testid="usage-model"
          ref={chip => {
            modelChips.add(chip);
            onCleanup(() => modelChips.delete(chip));
          }}
          onClick={() => void modelSwitch.openDialog()}
        >
          <span class="truncate">{name()}</span>
        </button>
      </Show>
    );
  };
  const spendByModel = () => (
    <Show when={modelSwitch.spend()}>
      {rows => (
        <section aria-label="Spend per model" data-testid="spend-by-model">
          {/* The per-model dollars are API-rate equivalents (WUI-AREQ1): labelled as the
              cost popup labels its API-equivalent sections. */}
          <h3
            class="mb-1 text-[11px] font-semibold uppercase tracking-wide text-muted"
            title={API_EQUIVALENT_TOOLTIP}
          >
            By model, with the sub-agents ({API_EQUIVALENT_LABEL})
          </h3>
          <For each={rows()}>
            {row => (
              <div class="mb-1.5" data-testid="spend-by-model-row">
                <div class="flex justify-between gap-3">
                  <span class="text-heading" title={modelTooltip(row.model)}>
                    {modelLabel(row.model)}
                  </span>
                  <span class="tabular-nums text-heading">{row.total}</span>
                </div>
                <For each={row.parts}>
                  {part => (
                    <div class="flex justify-between gap-3 pl-3 text-secondary">
                      <span class="truncate">
                        {part.subAgent ? '↳ ' : ''}
                        {part.who}
                      </span>
                      <span class="tabular-nums">{part.cost}</span>
                    </div>
                  )}
                </For>
              </div>
            )}
          </For>
        </section>
      )}
    </Show>
  );
  const usageGroup = () => (
    <div class="flex min-w-0 items-center gap-1.5" data-testid="instructions-usage-group">
      <StatusRowChips
        grouped={{ leading: modelSegment() }}
        chips={statusChips.chips()}
        costPopup={
          // One per-model table (TDP-AREQ24): the page's, with the sub-agents,
          // in place of the popup's own "By model" when the page has one.
          modelSwitch.spend() && statusChips.costPopup()
            ? withoutByModel(statusChips.costPopup()!)
            : statusChips.costPopup()
        }
        contextPopup={statusChips.contextPopup()}
        // The runway chip and the account popup (WPAR-AREQ3): none without the account service.
        account={
          accountPopup.available
            ? {
                segment: accountPopup.segment() ?? null,
                rows: accountPopup.rows() ?? [],
                button: accountPopup.button() ?? null,
                notes: accountPopup.notes() ?? [],
                picker: accountPopup.picker() ?? null,
                onOpen: accountPopup.open,
                onSwitch: accountPopup.beginSwitch,
              }
            : undefined
        }
        contextBreakdown={contextBreakdown.view()}
        onContextOpen={contextBreakdown.open}
        onContextRefresh={contextBreakdown.refresh}
        onContextTick={contextBreakdown.tick}
        onShowRealCostChange={value => void statusChips.setShowRealCost(value)}
        preferenceError={statusChips.state().preferenceError}
        {...(modelSwitch.spend() ? { costPopupExtra: spendByModel() } : {})}
        {...(usagePopup ? { initialOpen: usagePopup } : {})}
      />
      <Show when={healthChips() && healthChips()!.haltsPrevented.count > 0}>
        <div class="hidden flex-none @min-[740px]:flex" data-testid="usage-halts">
          <TaskHealthChips
            chips={healthChips()!}
            onActivate={handleHealthChipActivate}
            only="halts"
            hideEmpty
          />
        </div>
      </Show>
      {/* Shown when the TUI shows it: while the session takes snapshots, at
          any count (SVSB-AREQ1); it opens the Snapshot Browser. */}
      <Show when={healthChips()?.changesRecorded.shown}>
        <div class="hidden flex-none @min-[960px]:flex" data-testid="usage-changes">
          <TaskHealthChips
            chips={healthChips()!}
            onActivate={handleHealthChipActivate}
            only="changes"
          />
        </div>
      </Show>
    </div>
  );
  // Attach files and record a voice message (the composer's buttons, Rich Text only).
  let filePicker: HTMLInputElement | undefined;
  const composerControls = () => (
    <>
      <input
        ref={filePicker}
        type="file"
        multiple
        class="hidden"
        data-testid="composer-file-input"
        onChange={event => {
          composer.addFiles([...(event.currentTarget.files ?? [])]);
          event.currentTarget.value = '';
        }}
      />
      <button
        type="button"
        class={barIconButtonClass()}
        title="Attach files (sent by name only: uploading is not supported yet)"
        aria-label="Attach files"
        data-testid="composer-attach"
        onClick={() => filePicker?.click()}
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
            d="M15.172 7l-6.586 6.586a2 2 0 102.828 2.828l6.414-6.586a4 4 0 00-5.656-5.656l-6.415 6.585a6 6 0 108.486 8.486L20.5 13"
          />
        </svg>
      </button>
      <Show when={composer.canRecord}>
        <button
          type="button"
          class={barIconButtonClass({ on: composer.recording() })}
          title={
            composer.recording() ? 'Stop recording and attach the clip' : 'Record a voice message'
          }
          aria-label="Record a voice message"
          aria-pressed={composer.recording()}
          data-testid="composer-record"
          onClick={() => void composer.toggleRecording()}
        >
          <svg
            class={`h-4 w-4 ${composer.recording() ? 'text-status-error' : ''}`}
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
            aria-hidden="true"
          >
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M12 15a3 3 0 003-3V6a3 3 0 10-6 0v6a3 3 0 003 3zm0 0v4m-4 0h8m-12-7a8 8 0 0016 0"
            />
          </svg>
        </button>
      </Show>
    </>
  );
  const attachmentChips = () => (
    <Show when={composer.attachments().length > 0 || composer.error()}>
      <For each={composer.attachments()}>
        {attachment => (
          <span
            class="inline-flex max-w-56 items-center gap-1 rounded border border-bdr-subtle bg-surface-hover px-1.5 py-0.5 text-[10px] text-secondary"
            data-testid="composer-attachment"
            data-kind={attachment.kind}
          >
            <span aria-hidden="true">{attachment.kind === 'voice' ? '🎙' : '📎'}</span>
            <span class="min-w-0 truncate">{attachment.name}</span>
            <span class="flex-none text-muted">
              {attachment.kind === 'voice' && attachment.durationMs !== undefined
                ? `${Math.round(attachment.durationMs / 1000)} s`
                : formatAttachmentSize(attachment.sizeBytes)}
            </span>
            <button
              type="button"
              class="flex-none text-muted hover:text-status-error-text"
              aria-label={`Remove ${attachment.name}`}
              data-testid="composer-attachment-remove"
              onClick={() => composer.remove(attachment.id)}
            >
              ×
            </button>
          </span>
        )}
      </For>
      <Show when={composer.error()}>
        {message => (
          <span
            class="text-[10px] text-status-error-text"
            role="alert"
            data-testid="composer-error"
          >
            {message()}
          </span>
        )}
      </Show>
    </Show>
  );

  return (
    <Show
      when={task() || activeChatSession()}
      fallback={
        <Show
          when={!taskDetailsResolving()}
          fallback={<TaskDetailsLoadingPageView taskId={taskId()} />}
        >
          {/* A chat the route names, held back until the viewer confirms it is them (SDS6). */}
          <Present when={historyStepUp()} fallback={<TaskDetailsNotFoundState />}>
            {requirement => (
              <div class="mx-auto mt-16 w-full max-w-md px-4" data-testid="chat-history-step-up">
                <StepUpPrompt
                  requirement={requirement()}
                  onGranted={() => {
                    setHistoryStepUp(null);
                    setHistoryReadGeneration(generation => generation + 1);
                  }}
                  onDismiss={() => setHistoryStepUp(null)}
                />
              </div>
            )}
          </Present>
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
            menu; the single breadcrumb (workspace › milestone ring, priority light,
            task title, live agents | share, open in IDE); the search; the files
            toggle — and the session's
            activity strip as its top edge, flush with the top of the viewport. What is only informational lives in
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
                maximized={expandedSidebar() === 'left'}
                otherMaximized={expandedSidebar() === 'right'}
                onMaximizedChange={maximized => setExpandedSidebar(maximized ? 'left' : null)}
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
              {/* Title › ring › priority (the operator, 2026-11-24), then the live
                  agents, a divider and the session's icons (share, open in IDE).
                  The ring, the priority and the icons sit outside the crumbs' nav,
                  which clips sideways to truncate a long title, so that their menus
                  are never cut off at its edge. The branch is the status bar's. */}
              <div class="flex min-w-0 flex-1 items-center gap-1">
                {/* Title › pie › priority (operator, 2026-11-24: "We can also
                    move the title before the progress bar circle and the
                    priority setter"; TOP-63). */}
                <div class="min-w-0">
                  <SessionBreadcrumbs
                    sessionPath={[
                      {
                        id: focusedSessionId() ?? taskId() ?? 'task',
                        // A fork's name is part of its title (operator, 2026-11-21).
                        name: forkDisplayTitle(
                          promptDisplayTitle(
                            task()?.prompt,
                            `Task ${focusedSessionId() ?? taskId()}`,
                            160,
                          ),
                          forkTitleName(),
                        ),
                        isActive: true,
                      },
                    ]}
                    sessions={sessionInfos()}
                    sessionGraph={sessionGraph()}
                    currentSessionId={focusedSessionId() ?? taskId() ?? ''}
                    onNavigate={id => navigate(`/tasks/${encodeURIComponent(id)}`)}
                  />
                </div>
                <Present when={breadcrumbProgress()}>
                  {progress => (
                    <div class="relative flex-none" ref={progressAnchor}>
                      <button
                        type="button"
                        onClick={() => setShowTaskProgress(!showTaskProgress())}
                        aria-expanded={showTaskProgress()}
                        class="inline-flex h-6 w-6 flex-none items-center justify-center rounded transition-colors hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand/60"
                        title={`${progress().text}${
                          progress().current ? ` · now ${progress().current}` : ''
                        } — milestones and sessions`}
                        aria-label={`${progress().text}. Open the milestones and sessions`}
                        data-testid="breadcrumb-progress"
                      >
                        <ProgressDot
                          tone={progressDotTone(focusedSessionStatus())}
                          fraction={progress().fraction}
                          size={10}
                          title={progress().text}
                          testId="breadcrumb-progress-dot"
                        />
                      </button>
                      {/* The milestones and the sessions, a popup under the pie
                        like the bar's other popups (the operator, 2026-11-19);
                        its top row is the branch with a copy button. */}
                      <TaskProgressViewer
                        anchored
                        anchor={progressAnchor}
                        isOpen={showTaskProgress()}
                        onClose={() => setShowTaskProgress(false)}
                        branch={branchName()}
                        {...(canCopyBranch() ? { onCopyBranch: () => void copyBranchName() } : {})}
                        branchCopy={branchCopy()}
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
                    </div>
                  )}
                </Present>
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
                {/* The live agents right of the title, before the divider (the
                    operator, 2026-11-19). */}
                <Show when={managerFollowup.activeAgents().length > 0 || managerAskerPair()}>
                  <ActiveAgentsPill
                    agents={managerFollowup.activeAgents()}
                    pair={managerAskerPair()}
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
                <span
                  class="mx-0.5 h-4 w-px flex-none bg-bdr"
                  aria-hidden="true"
                  data-testid="breadcrumb-actions-divider"
                />
                <div class="flex flex-none items-center" data-testid="breadcrumb-actions">
                  {/* Session-Sharing M7: Share control (mode/scope/TTL + Manage). */}
                  <Show when={focusedSessionId()}>
                    <ShareControl
                      compact
                      small
                      downloads={downloads()}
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
                </div>
              </div>
            </>
          }
          actions={
            <>
              {/* The "Search specs, tasks, sessions…" box of the April design
                  (⌘K / Ctrl+K); its completions drop down under it as the
                  operator types (the operator, 2026-11-19). */}
              <TopBarSearch
                complete={searchCompletions}
                onSelect={openSearchCompletion}
                disabled={!workspacePath()}
                bindShortcut={active()}
                {...(workspacePath() ? {} : { title: 'No workspace path available' })}
                testId="semantic-search-toggle"
              />
            </>
          }
          right={
            <>
              <TaskDetailsSidebarToggleButton
                side="right"
                active={taskDetailsLayout().isFilesVisible}
                onClick={() => {
                  // A hidden sidebar is not at the full width any more.
                  if (expandedSidebar() === 'right') setExpandedSidebar(null);
                  setFilesVisible(visible => !visible);
                }}
                // Double-click (or Shift+Enter) maximizes the Files view, as the
                // home page's changes sidebar: the diff and the pinned list
                // reflow to the page's width.
                maximized={expandedSidebar() === 'right'}
                otherMaximized={expandedSidebar() === 'left'}
                onMaximizedChange={maximized => setExpandedSidebar(maximized ? 'right' : null)}
              />
            </>
          }
          edge={
            /* TDP-AREQ7: the session timeline, the top edge of the top bar (flush
               with the viewport's top); its popups open downward. */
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
                    placement="below"
                    {...(viewMoment() !== undefined
                      ? { viewingMs: viewMoment()! }
                      : stripViewingMs() !== undefined
                        ? { viewingMs: stripViewingMs()! }
                        : {})}
                    scrubMode={scrubMode()}
                    onScrub={scrub}
                    onScrubModeChange={setScrubMode}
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

        <TaskDetailsShell
          class="flex-1"
          layout={taskDetailsLayout()}
          resizable
          expanded={expandedSidebar()}
          onExpandedChange={setExpandedSidebar}
          onSidebarHide={hideSidebar}
          onSidebarsFit={sidebarsFit}
          sidebarLabels={{ right: 'Changes' }}
          taskList={<WorkspaceSidebar vm={sidebar} />}
          center={
            <Show
              when={!activeChatSession()}
              fallback={
                <ChatConversationHistoryView
                  detail={activeChatSession()!}
                  turns={activeChatTurns()}
                />
              }
            >
              <>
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
                {/* The focused session's open questions (feedback requests), one
                    row each at the very top of the centre column, three at most
                    with paging (TDP-AREQ22); a row opens its form over the feed. */}
                <OpenQuestions
                  questions={focusedFeedbackRequests()}
                  openId={openFeedbackId()}
                  focusFormOf={focusFormOf()}
                  onFormFocused={() => setFocusFormOf(null)}
                  manager={managerState}
                  onStopComposing={item => void stopManagerComposing(item.id)}
                  onAskOriginal={askOriginal}
                  originalText={reframed => reframedItem(reframed)?.question}
                  sessionView={embeddedSessionView}
                  bottomEdge={centerDock}
                  onOpen={setOpenFeedbackId}
                  asker={feedbackRequestAsker}
                  error={feedbackError()}
                  retrying={feedbackRetrying()}
                  onRetry={retryFeedbackRespond}
                  onRespond={handleFeedbackRespond}
                />
                <Show
                  when={
                    clientMounted() &&
                    focusedSessionId() !== undefined &&
                    focusedSessionStatus() !== undefined
                  }
                >
                  {/* The Manager's transcript (TDP-AREQ26): while a reframed
                      question's form shows the asking session, or when the
                      operator picks the Manager in the top bar's pair. */}
                  <Show when={managerTranscriptShown() && reframedShown()?.sessionId} keyed>
                    {managerSessionId => (
                      <div
                        class="flex min-h-0 flex-1 flex-col"
                        data-testid="center-view-manager-transcript"
                        data-session-id={managerSessionId}
                      >
                        <ActivityFeed
                          agentName="Manager"
                          sessionId={managerSessionId}
                          subscribeToSessionEvents={events}
                          sessionStatus={sessionStatusOf(managerSessionId)}
                          class="min-h-0 flex-1"
                          onOpenFileLink={handleOpenFileLink}
                          verbosity={verbosity()}
                        />
                      </div>
                    )}
                  </Show>
                  {/* The focused (asking) session's viewer. TDP-AREQ11: its views
                      stay mounted; the other ones are hidden and inert. */}
                  <div
                    class="flex min-h-0 flex-1 flex-col"
                    classList={{ hidden: managerTranscriptShown() }}
                    ref={hiddenWhen(managerTranscriptShown)}
                    aria-hidden={managerTranscriptShown() ? 'true' : undefined}
                    data-testid="center-session-viewer"
                  >
                    <SessionViewer
                      view={centerView()}
                      hostRef={(kind, element) => {
                        if (kind !== 'terminal') return;
                        terminalHost = element;
                        createEffect(() => {
                          const layout = terminalViewLayout();
                          element.setAttribute(
                            'data-terminal-grid-cols',
                            String(terminalGrid().cols),
                          );
                          element.setAttribute(
                            'data-terminal-grid-rows',
                            String(terminalGrid().rows),
                          );
                          element.setAttribute('data-terminal-scroll', String(layout.scroll));
                          element.setAttribute('data-terminal-letterbox', String(layout.letterbox));
                        });
                      }}
                      activity={
                        <Show when={focusedSessionId()} keyed>
                          {ownerSessionId => (
                            <ActivityFeed
                              agentName={agentName()}
                              agentModel={agentModel()}
                              sessionId={ownerSessionId}
                              subscribeToSessionEvents={events}
                              sessionStatus={focusedSessionStatus()!}
                              initialEvents={initialActivityEvents}
                              initialEventsOwnerSessionId={initialActivityEventsOwnerSessionId}
                              leading={
                                <>
                                  <Present when={startingPointEvent()}>
                                    {event => <StartingPointCard event={event()} />}
                                  </Present>
                                  <Present when={contractionPanel()}>
                                    {panel => <ContractionPanel panel={panel()} />}
                                  </Present>
                                </>
                              }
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
                              forkCardId={pendingForkCardId()}
                              onForkSlot={setForkSlot}
                              onOpenFileLink={handleOpenFileLink}
                              onOpenInRawLlm={openInRawLlm}
                              verbosity={verbosity()}
                              focusTimestampMs={viewMoment()}
                            />
                          )}
                        </Show>
                      }
                      llmOpened={rawLlmOpened()}
                      llm={
                        <LlmTrafficPanel
                          vm={rawLlm}
                          onGui={ms => showMomentIn('activity', ms)}
                          onTui={ms => showMomentIn('terminal', ms)}
                        />
                      }
                      terminalOpened={terminalOpened()}
                      terminal={
                        <>
                          {/* One xterm per session (TDP-AREQ26): while a reframed
                              question's form shows this session's TUI, the
                              terminal moves into the form and back, never
                              remounted. */}
                          <Show when={terminalInForm()}>
                            <p
                              class="m-0 px-3 py-2 text-xs text-secondary"
                              data-testid="terminal-shown-in-question"
                            >
                              Terminal shown in the question
                            </p>
                          </Show>
                          <Relocatable
                            to={terminalInForm() ? embeddedTerminalSlot() : null}
                            class="contents"
                            nodeClass="h-full"
                            testId="terminal-home"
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
                                {...(createTerminalEventSource
                                  ? { createEventSource: createTerminalEventSource }
                                  : {})}
                                {...(createTerminalSocket
                                  ? { createSocket: createTerminalSocket }
                                  : {})}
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
                                // Opens on the latest state, never a visible replay (TDP-AREQ7).
                                loadLatest={() => {
                                  const client = terminalKeyframes();
                                  return client
                                    ? client.at(LATEST_MOMENT_MS)
                                    : Promise.reject(new Error('no keyframes'));
                                }}
                              />
                            </Show>
                            {/* TDP-AREQ7: the terminal at the strip's moment (a hover
                                preview or a committed seek), over the live one. */}
                            <Show when={viewMoment() !== undefined && terminalKeyframes()}>
                              {client => (
                                <TerminalSeekPreview
                                  atMs={viewMoment()!}
                                  load={ms => client().at(ms)}
                                  committed={timelineFocusMoment() !== undefined}
                                  onBackToLive={backToLive}
                                />
                              )}
                            </Show>
                          </Relocatable>
                        </>
                      }
                    />
                  </div>
                </Show>
                {/* The bottom dock (the request cards and the composer): an open
                    question's form drops down over the feed and stops above it. */}
                <div class="flex-none" ref={setCenterDock}>
                  <Show when={loginRequests.hasPending()}>
                    <div
                      class="center-column border-t border-bdr-subtle py-2 [--center-column-pad:0.75rem]"
                      data-testid="login-required-host"
                    >
                      <LoginRequiredCard
                        vm={loginRequests.vm}
                        revision={loginRequests.requests}
                        onCancelled={() => loginRequests.sync()}
                        onResolved={() => loginRequests.sync()}
                      />
                    </div>
                  </Show>
                  <Show when={approvalRequests.hasPending()}>
                    <div
                      class="center-column border-t border-bdr-subtle py-2 [--center-column-pad:0.75rem]"
                      data-testid="approval-request-host"
                    >
                      <ApprovalRequestCard
                        vm={approvalRequests.vm}
                        revision={approvalRequests.requests}
                        onResolved={() => approvalRequests.sync()}
                      />
                    </div>
                  </Show>
                  <Show when={sudoApprovals.hasPending()}>
                    <div
                      class="center-column border-t border-bdr-subtle py-2 [--center-column-pad:0.75rem]"
                      data-testid="sudo-approval-host"
                    >
                      <SudoApprovalCard
                        vm={sudoApprovals.vm}
                        onResolved={() => sudoApprovals.sync()}
                      />
                    </div>
                  </Show>
                  <Show when={domainApprovals.hasPending()}>
                    <div
                      class="center-column border-t border-bdr-subtle py-2 [--center-column-pad:0.75rem]"
                      data-testid="domain-approval-host"
                    >
                      <DomainApprovalCard
                        vm={domainApprovals.vm}
                        onResolved={() => domainApprovals.sync()}
                      />
                    </div>
                  </Show>
                  <Show when={suggestions.hasPending()}>
                    <div
                      class="center-column border-t border-bdr-subtle py-2 [--center-column-pad:0.75rem]"
                      data-testid="suggestion-host"
                    >
                      <SuggestionCard
                        vm={suggestions.vm}
                        revision={suggestions.suggestions}
                        onResolved={() => suggestions.sync()}
                      />
                    </div>
                  </Show>
                  {/*
                    TDP-AREQ4 with the operator's bottom row (2026-11-19): in the Terminal
                    view the agent's native TUI has its own input box, so the card
                    collapses to its bottom row (the view switch, the spend and the
                    context), as it does in LLM (TDP-AREQ24); the text area stays
                    mounted but hidden, so a half-typed instruction survives a switch.
                  */}
                  {/* No rule over the composer: its frame is the boundary. Collapsed
                      to its bottom row (no frame), the rule separates it. */}
                  <div
                    class="center-column"
                    classList={{ 'border-t border-bdr-subtle': centerView() !== 'activity' }}
                    data-testid="instructions-card-host"
                    data-collapsed={centerView() !== 'activity' ? '' : undefined}
                    data-fork-inline={inlineFork() ? '' : undefined}
                  >
                    <Relocatable
                      to={inlineFork()?.element}
                      focusTarget={root =>
                        root.querySelector<HTMLElement>('[data-testid="instructions-input"]')
                      }
                    >
                      <InstructionsCard
                        flush
                        onSubmit={text => void handleSubmitPrompt(text)}
                        {...(composerAutocomplete ? { autocomplete: composerAutocomplete } : {})}
                        onStop={() => void handleStopFocusedSession()}
                        isProcessing={false}
                        isForkMode={pendingBranchPoint() !== null}
                        onCancelFork={cancelPendingBranch}
                        forkEdge={inlineFork()?.edge()}
                        forkFrom={inlineFork()?.at}
                        onRevealFork={() => inlineFork()?.reveal()}
                        {...(pendingBranchPoint() !== null
                          ? { placeholder: 'Continue from selected timeline moment...' }
                          : {})}
                        submissionState={promptSubmissionState()}
                        showModelSelector={false}
                        collapsed={centerView() !== 'activity'}
                        leading={viewSwitch()}
                        center={usageGroup()}
                        composerControls={composerControls()}
                        collapsedControls={watchOnlyToggle()}
                        attachments={attachmentChips()}
                      />
                    </Relocatable>
                  </div>
                  <div
                    class="sr-only"
                    role="status"
                    aria-live="polite"
                    data-testid="fork-composer-announcer"
                  >
                    {forkAnnouncement()}
                  </div>
                </div>
              </>
            </Show>
          }
          files={reviewSidebar()}
        />

        {/* The page status bar: ONE line of what is informational about the
            focused session (operator, 2026-11-18). Left: its handle, upgrade
            state and where it stands in the inbox, and the session and fork
            selectors; right: its health (only when there is something to say).
            No branch name and no feedback badge (the operator, 2026-11-19). The agent is the chat's avatars, the
            priority the breadcrumb's light and the editor the Open in IDE
            icon's own choice; the starting point is not shown ("technical
            information that's not that relevant"). Last, at the right end, the
            inbox's ‹ Prev, bell and Next › (operator, 2026-11-18), there while
            the task loads too. */}
        <Show
          when={task()}
          fallback={
            <PageStatusBar
              testId="task-details-status-bar"
              active={active()}
              label="Session status"
              trailing={<StatusBarInbox />}
            />
          }
        >
          <PageStatusBar
            testId="task-details-status-bar"
            active={active()}
            trailing={<StatusBarInbox />}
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
                  {/* The shared select (app.css) at the bar's 24 px, with a visible label. */}
                  <label class="flex items-center gap-1.5 text-xs text-muted">
                    Session
                    <select
                      class="h-6 max-w-56 truncate text-xs"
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
                  </label>
                </Show>
                <Show when={branchOptions().length > 0}>
                  <label class="flex items-center gap-1.5 text-xs text-muted">
                    Fork
                    <select
                      class="h-6 max-w-48 truncate text-xs"
                      value={selectedBranchId() ?? ''}
                      onInput={event => handleBranchSelection(event.currentTarget.value)}
                      onChange={event => handleBranchSelection(event.currentTarget.value)}
                      // "Fork": a session-level branch ("branch" is the workspace's).
                      title="Fork: the session's diff, or one of its forks'"
                      data-testid="task-details-branch-selector"
                    >
                      <option value="">Session diff</option>
                      <For each={branchOptions()}>
                        {branch => <option value={branch.id}>{branch.name ?? branch.id}</option>}
                      </For>
                    </select>
                  </label>
                </Show>
              </>
            }
            end={
              <>
                {/* The halts prevented and the changes recorded are the
                    instructions card's (the operator, 2026-11-19): the right
                    group is the inbox's. */}
                <ContextReconstructionHint
                  hint={contextReconstructionHint()}
                  class="max-w-[20rem] flex-none"
                />
                {/* Cost, spending rate and context (WPAR-AREQ1, WPAR-AREQ2) are the
                    instructions card's bottom row's (the operator, 2026-11-19). */}
              </>
            }
          />
        </Show>

        <ModelSwitchDialog vm={modelSwitch} anchor={modelChip} />

        {/* Session-Analytics M4: AgentHarborFS Snapshot Browser recorded-changes
            management surface, opened by the "changes recorded" chip. Reclaim
            updates the footprint override so the header chip refreshes live. */}
        <Show when={showSnapshotBrowser()}>
          <div
            class="modal-backdrop fixed inset-0 z-40 flex items-center justify-center p-6"
            data-testid="snapshot-browser-overlay"
          >
            <div class="popup-surface max-h-[85vh] w-full max-w-3xl overflow-y-auto rounded-xl p-5">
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
