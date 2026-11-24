/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page (specs/WebUI-PRD.md § Home: the Conversation Page): the left
 * sidebar (the task page's own, `WorkspaceSidebar`), the Manager conversation as a chat in the middle with an input
 * that names no model or repository, and the changes sidebar on the right
 * (WHOME-AREQ1..WHOME-AREQ6, TDP-AREQ17). Renders only from its ViewModel and
 * from components (WTA-AREQ3).
 */

import { Title } from '@solidjs/meta';
import { For, Show, createEffect, on, onCleanup, type JSX } from 'solid-js';
import { createStickToBottom } from '@agent-harbor/webui-shared/lib/stick-to-bottom';

import { InstructionsCard } from '@agent-harbor/webui-shared/components/task-details/InstructionsCard';
import {
  LaunchOptionsModal,
  CODING_TASK_SEND_TO,
} from '@agent-harbor/webui-shared/components/task-feed/draft/LaunchOptionsModal';

import { WorkspaceSidebar } from '../../components/sidebar/WorkspaceSidebar';
import { ChangesSidebar as ReviewSidebar } from '../../components/changes-sidebar/ChangesSidebar';
import { HamburgerMenu } from '../../components/layout/HamburgerMenu';
import { StatusBarInbox } from '../../components/common/InboxNavigation';
import { PageStatusBar } from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';
import {
  PageTopBar,
  TopBarSearch,
} from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import {
  TaskDetailsShell,
  TaskDetailsSidebarToggleButton,
} from '@agent-harbor/webui-shared/components/task-details/TaskDetailsShell';
import { ConversationTurnCard } from '../../components/task-details/ConversationTurnCard';
import { OpenQuestions } from '../../components/task-details/OpenQuestions';
import { PageTitleCrumbs } from '../../components/layout/PageWorkspaceSwitcher';
import { SEND_TO_CHOICES, sendToLabel, type HomePageVM } from './home-page-vm';
import type { Conversation, Turn as TurnRecord } from './types';

const AUTHOR_LABEL: Record<TurnRecord['author'], string> = {
  operator: 'You',
  manager: 'Manager',
  system: 'System',
};

/**
 * What Ctrl+Enter (⌘+Enter) fired from the new-conversation page
 * (WHOME-AREQ10): one row per message, newest first, each saying it is
 * starting, linking to the conversation it started, or showing why it failed
 * with Retry. A polite live region, so a screen reader hears each outcome.
 */
function FiredList(props: { vm: HomePageVM }) {
  const vm = props.vm;
  const started = () => vm.fired().filter(f => f.state === 'started').length;
  return (
    <Show when={vm.fired().length > 0}>
      <section
        class="mt-3 rounded-lg border border-bdr-subtle bg-surface-overlay"
        aria-label="Sent from this page"
        data-testid="home-fired"
      >
        <header class="flex items-center gap-2 border-b border-bdr-subtle px-3 py-1.5 text-xs text-secondary">
          <span class="font-medium text-heading">Sent from this page</span>
          <span class="tabular-nums">{vm.fired().length}</span>
          <Show when={started() > 0}>
            <button
              type="button"
              class="ml-auto rounded px-1.5 py-0.5 text-xs text-secondary hover:bg-surface-hover hover:text-primary"
              data-testid="home-fired-clear"
              onClick={() => vm.clearFired()}
            >
              Clear started
            </button>
          </Show>
        </header>
        <ul class="max-h-48 divide-y divide-bdr-subtle overflow-y-auto" aria-live="polite">
          <For each={vm.fired()}>
            {item => (
              <li
                class="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5 px-3 py-1.5 text-xs"
                data-testid="home-fired-row"
                data-state={item.state}
              >
                <span class="flex h-4 w-4 flex-none items-center justify-center" aria-hidden="true">
                  <Show when={item.state === 'sending'}>
                    <span class="h-3 w-3 animate-spin rounded-full border-2 border-brand border-t-transparent motion-reduce:animate-none" />
                  </Show>
                  <Show when={item.state === 'started'}>
                    <span class="text-status-success">✓</span>
                  </Show>
                  <Show when={item.state === 'failed'}>
                    <span class="text-status-error">!</span>
                  </Show>
                </span>
                <Show
                  when={item.state === 'started' && item.href}
                  fallback={
                    <span class="min-w-0 flex-1 truncate text-primary" title={item.text}>
                      {item.title}
                    </span>
                  }
                >
                  {href => (
                    <a
                      href={href()}
                      class="min-w-0 flex-1 truncate text-brand hover:underline"
                      title={item.text}
                      data-testid="home-fired-link"
                      onClick={event => {
                        if (event.metaKey || event.ctrlKey || event.shiftKey || event.button !== 0)
                          return;
                        event.preventDefault();
                        vm.openPath(href());
                      }}
                    >
                      {item.title}
                    </a>
                  )}
                </Show>
                <span class="flex-none text-secondary" data-testid="home-fired-state">
                  {item.state === 'sending'
                    ? 'Starting…'
                    : item.state === 'failed'
                      ? 'Not sent'
                      : item.kind === 'conversation'
                        ? 'Conversation started'
                        : item.kind === 'scheduled-task'
                          ? 'Task scheduled'
                          : 'Task started'}
                </span>
                <Show when={item.state === 'failed'}>
                  <button
                    type="button"
                    class="flex-none rounded px-1.5 py-0.5 text-xs text-brand hover:bg-surface-hover"
                    data-testid="home-fired-retry"
                    onClick={() => vm.retryFired(item.key)}
                  >
                    Retry
                  </button>
                </Show>
                <button
                  type="button"
                  class="flex h-5 w-5 flex-none items-center justify-center rounded text-muted hover:bg-surface-hover hover:text-primary"
                  aria-label={`Dismiss ${item.title}`}
                  data-testid="home-fired-dismiss"
                  onClick={() => vm.dismissFired(item.key)}
                >
                  ✕
                </button>
                {/* The reason, on its own line under the title (HOME-48). */}
                <Show when={item.state === 'failed'}>
                  <span
                    class="order-last min-w-0 basis-full truncate pl-6 text-status-error-text"
                    title={item.error}
                    data-testid="home-fired-error"
                  >
                    {item.error}
                  </span>
                </Show>
              </li>
            )}
          </For>
        </ul>
      </section>
    </Show>
  );
}

/** A Manager conversation's turn: the task page's chat turn, with the fork that served it. */
function Turn(props: { turn: TurnRecord; index: number }) {
  return (
    <div
      data-turn={props.turn.seq}
      data-role={props.turn.author}
      data-pending={props.turn.seq < 0 ? '' : undefined}
    >
      <ConversationTurnCard
        index={props.index}
        speaker={AUTHOR_LABEL[props.turn.author]}
        role={props.turn.author}
        mine={props.turn.author === 'operator'}
        content={props.turn.text}
        timestamp={new Date(props.turn.at).toLocaleTimeString()}
        meta={
          <Show when={props.turn.forkSessionId}>
            {fork => (
              <a
                class="font-mono hover:text-primary"
                href={`/tasks/${encodeURIComponent(fork())}`}
                title="The fork that served this turn"
              >
                {fork()}
              </a>
            )}
          </Show>
        }
      />
    </div>
  );
}

/**
 * The event a conversation was started on (HOME-22): the first row of the
 * feed, a system row with the event glyph, naming the event and linking to
 * its source. A server that sends only `originReason` is shown that sentence.
 */
function OriginEventRow(props: { conversation: Conversation }) {
  const event = () => props.conversation.originEvent ?? null;
  const text = () => event()?.title ?? props.conversation.originReason ?? '';
  return (
    <Show when={props.conversation.origin !== 'operator' && text()}>
      <div
        class="flex items-start gap-2 px-3 py-2 text-[13px] text-secondary"
        role="note"
        data-testid="home-origin-event"
        data-origin={props.conversation.origin}
      >
        <svg
          class="mt-0.5 h-4 w-4 flex-none text-status-waiting-text"
          fill="none"
          stroke="currentColor"
          stroke-width="2"
          stroke-linecap="round"
          stroke-linejoin="round"
          viewBox="0 0 24 24"
          aria-hidden="true"
        >
          <Show
            when={props.conversation.origin === 'schedule'}
            fallback={<path d="M13 2 3 14h9l-1 8 10-12h-9l1-8z" />}
          >
            <circle cx="12" cy="12" r="9" />
            <path d="M12 7v5l3 2" />
          </Show>
        </svg>
        <span class="min-w-0">
          <span class="text-muted">
            {props.conversation.origin === 'schedule' ? 'Scheduled' : 'Event'} ·{' '}
          </span>
          <Show when={event()?.url} fallback={<span class="text-primary">{text()}</span>}>
            {url => (
              <a
                class="text-primary underline decoration-bdr underline-offset-2 hover:text-heading"
                href={url()}
                target="_blank"
                rel="noopener noreferrer"
                data-testid="home-origin-event-link"
              >
                {text()}
              </a>
            )}
          </Show>
          <Show when={event() && props.conversation.originReason}>
            <span class="block text-xs text-secondary">{props.conversation.originReason}</span>
          </Show>
        </span>
      </div>
    </Show>
  );
}

function NewConversationIntro() {
  return (
    <div
      class="flex flex-col items-center gap-2 px-4 pb-4 text-center"
      data-testid="home-new-conversation"
    >
      <h1 class="text-xl font-bold text-heading">What should the Manager work on?</h1>
      <p class="max-w-md text-sm text-secondary">
        Ask a question, state a requirement or start an initiative. The Manager proposes AREQs for
        you to approve in the sidebar on the right.
      </p>
    </div>
  );
}

/**
 * A link to a conversation that does not exist (HOME-26): the server-error
 * notice's empty-state pattern, centred in the column, with the one way on.
 */
function ConversationNotFound(props: { onNewConversation: () => void }) {
  return (
    <div
      class="m-auto flex max-w-md flex-col items-center gap-2 px-4 py-8 text-center"
      data-testid="home-conversation-missing"
    >
      <h1 class="text-lg font-semibold text-heading">This conversation no longer exists</h1>
      <p class="text-sm text-secondary">
        It may have been removed, or the link is wrong. Start a new conversation with the Manager.
      </p>
      <button
        type="button"
        class="btn btn-primary mt-2 h-8 px-3 text-sm"
        data-testid="home-conversation-missing-new"
        onClick={() => props.onNewConversation()}
      >
        New Conversation
      </button>
    </div>
  );
}

/**
 * A one-line page notice at the top of the centre column (HOME-27): 12 px,
 * the role's icon, truncated with the full text in its tooltip.
 */
function PageNotice(props: {
  tone: 'info' | 'warning' | 'error';
  text: string;
  role?: 'note' | 'alert';
  testId?: string;
}) {
  const tone = {
    info: 'border-status-active/30 bg-status-active-bg text-status-active-text',
    warning: 'border-status-waiting/30 bg-status-waiting-bg text-status-waiting-text',
    error: 'border-status-error/30 bg-status-error-bg text-status-error-text',
  }[props.tone];
  return (
    <div
      class={`flex min-h-7 items-center gap-2 border-b px-4 py-1 text-xs ${tone}`}
      role={props.role}
      title={props.text}
      data-testid={props.testId}
    >
      <svg
        class="h-3.5 w-3.5 flex-none"
        fill="none"
        stroke="currentColor"
        stroke-width="2"
        stroke-linecap="round"
        stroke-linejoin="round"
        viewBox="0 0 24 24"
        aria-hidden="true"
      >
        <Show
          when={props.tone === 'info'}
          fallback={
            <>
              <path d="M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z" />
              <path d="M12 9v4m0 4h.01" />
            </>
          }
        >
          <circle cx="12" cy="12" r="9" />
          <path d="M12 16v-4m0-4h.01" />
        </Show>
      </svg>
      <span class="min-w-0 truncate">{props.text}</span>
    </div>
  );
}

function ChangesSidebar(props: { vm: HomePageVM }) {
  const scope = () => ({
    kind: 'manager' as const,
    ...(props.vm.conversationId() ? { conversationId: props.vm.conversationId()! } : {}),
  });
  return (
    <aside
      class="flex h-full min-h-0 flex-col overflow-hidden"
      aria-label="Changes"
      data-testid="home-changes-sidebar"
    >
      <Show
        when={props.vm.changes}
        fallback={
          <div class="p-4" data-testid="home-changes-placeholder">
            <h2 class="mb-2 text-xs font-bold tracking-wider text-muted uppercase">Changes</h2>
            <p class="text-xs text-secondary">
              Nothing to review yet. The AREQs the Manager proposes and its branches' changes appear
              here.
            </p>
          </div>
        }
      >
        {api => (
          <ReviewSidebar
            api={api()}
            scope={scope()}
            onOpenSession={props.vm.openSession}
            // A comment sent to the Manager opens the conversation it went to.
            onCommentSent={props.vm.openConversation}
            class="min-h-0 flex-1"
          />
        )}
      </Show>
    </aside>
  );
}

export function HomePageView(props: { vm: HomePageVM }): JSX.Element {
  const vm = props.vm;
  let input: HTMLTextAreaElement | undefined;

  // Follow new turns only while the reader is stuck to the bottom (the shared
  // createStickToBottom, the operator 2026-11-19): a scroll up by the reader
  // stops it at once, the very bottom resumes it, and new turns alone never
  // stop it.
  const stick = createStickToBottom();
  createEffect(
    on(
      () => vm.turns().length,
      (count, previous) => {
        if (previous === undefined || count > previous) stick.contentChanged();
      },
    ),
  );
  // A conversation opens at its latest turn.
  createEffect(on(vm.conversationId, () => stick.resume()));
  createEffect(() => {
    if (!vm.conversationId()) input?.focus();
  });

  return (
    <div class="flex h-full min-h-0 flex-col">
      <Title>
        {vm.conversation()?.title ? `${vm.conversation()!.title} — Agent Harbor` : 'Agent Harbor'}
      </Title>
      {/* The task page's top bar (PageTopBar), so the home and conversation pages
          and the task page share one header; the app's own navbar is not drawn
          above it (routes/(app).tsx). */}
      <PageTopBar
        testId="home-top-bar"
        left={
          <>
            <TaskDetailsSidebarToggleButton
              side="left"
              label="Toggle the conversations and branches sidebar"
              active={vm.layout().isTaskListVisible}
              onClick={() => vm.toggleTree()}
              maximized={vm.fullWidth() === 'left'}
              otherMaximized={vm.fullWidth() === 'right'}
              onMaximizedChange={maximized => vm.setFullWidth(maximized ? 'left' : null)}
            />
            <Show when={vm.menuSections}>
              {sections => <HamburgerMenu sections={sections()()} isActive={() => false} />}
            </Show>
          </>
        }
        crumbs={
          // The workspace switcher leads the crumbs, as on the task page.
          <PageTitleCrumbs
            services={vm.workspaceSwitcher}
            title={
              vm.conversationId()
                ? vm.missing()
                  ? 'Conversation not found'
                  : (vm.conversation()?.title ?? '…')
                : 'New conversation'
            }
          >
            <Show when={vm.conversation()?.origin && vm.conversation()!.origin !== 'operator'}>
              {/* A meta of the title: 11 px sentence case, the secondary text
                  (WUI-HF-2), not a 10 px uppercase tag. */}
              <span class="shrink-0 text-[11px] text-secondary">
                Started by the Manager ({vm.conversation()!.origin})
              </span>
            </Show>
            <Show when={vm.conversation()?.currentSessionId}>
              {fork => (
                <a
                  class="shrink-0 font-mono text-[11px] text-secondary hover:text-heading"
                  href={`/tasks/${encodeURIComponent(fork())}`}
                  title="The fork serving the current turn: its terminal and activity"
                  data-testid="home-live-fork"
                >
                  live: {fork()}
                </a>
              )}
            </Show>
          </PageTitleCrumbs>
        }
        actions={
          <>
            <Show when={vm.conversation()}>
              <Show
                when={vm.conversation()?.state === 'settled'}
                fallback={
                  <button
                    type="button"
                    class="btn btn-secondary h-7 px-2 text-xs"
                    data-testid="home-conversation-settle"
                    onClick={() => vm.settle()}
                  >
                    Settle
                  </button>
                }
              >
                <button
                  type="button"
                  class="btn btn-secondary h-7 px-2 text-xs"
                  data-testid="home-conversation-reopen"
                  onClick={() => vm.reopen()}
                >
                  Reopen
                </button>
              </Show>
            </Show>
            {/* The task page's search box with its completions (WHOME-AREQ7):
                the conversations and sessions, opened on Enter. */}
            <TopBarSearch
              complete={vm.searchCompletions}
              onSelect={vm.openSearchCompletion}
              bindShortcut
              testId="home-search"
            />
          </>
        }
        right={
          <TaskDetailsSidebarToggleButton
            side="right"
            label="Toggle the changes sidebar"
            active={vm.layout().isFilesVisible}
            onClick={() => vm.toggleChanges()}
            maximized={vm.fullWidth() === 'right'}
            otherMaximized={vm.fullWidth() === 'left'}
            onMaximizedChange={maximized => vm.setFullWidth(maximized ? 'right' : null)}
          />
        }
      />
      {/* The task page's shell (TDP-AREQ17): the same collapsible left and right
          sidebars and toggles, with the left sidebar and the changes sidebar in them. */}
      <TaskDetailsShell
        class="min-h-0 flex-1"
        layout={vm.layout()}
        testId="home-page"
        resizable
        expanded={vm.fullWidth()}
        onExpandedChange={vm.setFullWidth}
        onSidebarHide={vm.hideSidebar}
        onSidebarsFit={vm.sidebarsFit}
        sidebarLabels={{ right: 'Changes' }}
        taskList={<WorkspaceSidebar vm={vm.sidebar} />}
        center={
          <section
            class="flex min-h-0 min-w-0 flex-1 flex-col"
            aria-label="Conversation"
            data-testid="home-chat"
          >
            <Show when={vm.deploymentNote}>
              {note => (
                <PageNotice tone="info" role="note" text={note()} testId="home-deployment-note" />
              )}
            </Show>
            <Show when={vm.mocked().length > 0}>
              <PageNotice
                tone="warning"
                text={`Fixture data (the server has no route yet): ${vm.mocked().join(', ')}`}
                testId="home-mock-badge"
              />
            </Show>
            <Show when={vm.error()}>
              {error => <PageNotice tone="error" role="alert" text={error()} />}
            </Show>
            {/* FB-8 / HOME-21: the conversation's open questions, at the top of
                the column as the task page shows a session's. */}
            <Show when={vm.conversationId() && !vm.missing()}>
              <div class="relative flex-none" data-testid="home-questions">
                <OpenQuestions
                  questions={vm.questions()}
                  openId={vm.openQuestionId()}
                  onOpen={vm.setOpenQuestionId}
                  asker={vm.questionAsker}
                  error={vm.questionError()}
                  retrying={vm.questionRetrying()}
                  onRetry={vm.retryQuestion}
                  onRespond={vm.answerQuestion}
                />
                <Show
                  when={
                    vm.questions().length === 0 &&
                    vm.questionsUnavailable() &&
                    (vm.conversation()?.waiting.feedbackRequests ?? 0) > 0
                  }
                >
                  <PageNotice
                    tone="warning"
                    role="note"
                    text={`${vm.conversation()!.waiting.feedbackRequests} question${vm.conversation()!.waiting.feedbackRequests === 1 ? '' : 's'} wait${vm.conversation()!.waiting.feedbackRequests === 1 ? 's' : ''} in this conversation, but they cannot be shown here: ${vm.questionsUnavailable()} Answer from the inbox.`}
                    testId="home-questions-unavailable"
                  />
                </Show>
              </div>
            </Show>

            <div
              ref={element => onCleanup(stick.attach(element))}
              class={`flex flex-col overflow-y-auto py-2 ${vm.conversationId() ? 'flex-1' : 'mt-auto flex-none'}`}
              data-testid="home-chat-scroll"
            >
              <Show when={vm.conversationId()} fallback={<NewConversationIntro />}>
                <Show when={vm.missing()}>
                  <ConversationNotFound onNewConversation={vm.newConversation} />
                </Show>
                {/* The turns as the task page's feed rows: one background, no
                    cards (WHOME-AREQ7, the operator 2026-11-19). */}
                <div class="flex w-full flex-col">
                  <Show when={vm.conversation()}>{c => <OriginEventRow conversation={c()} />}</Show>
                  <For each={vm.turns()}>
                    {(turn, index) => <Turn turn={turn} index={index()} />}
                  </For>
                  <Show when={vm.awaitingReply()}>
                    <div
                      class="px-3 py-2 text-xs text-muted italic"
                      data-testid="home-awaiting-reply"
                    >
                      The Manager is working on it…
                    </div>
                  </Show>
                </div>
              </Show>
            </div>

            {/* The instructions card as the task page draws it (flush). In a
                conversation it runs full width along the column's bottom edge;
                on a new conversation it is centred right under the intro, the
                two read as one unit (HOME-8); it docks once the conversation
                exists. */}
            {/* Nothing to reply to on a conversation that does not exist (HOME-26). */}
            <Show when={!vm.missing()}>
              <div
                class={
                  vm.conversationId()
                    ? 'border-t border-bdr-subtle'
                    : 'mx-auto mb-auto w-full max-w-[720px] px-4'
                }
                data-testid="home-instructions-host"
              >
                <Show when={vm.notice()}>
                  <p class="px-3 pt-2 text-xs text-status-waiting-text" role="status">
                    {vm.notice()}
                  </p>
                </Show>
                <Show when={vm.sendTo()}>
                  {target => (
                    <div
                      class="mx-3 mt-2 inline-flex items-center gap-2 rounded-full border border-bdr bg-surface-overlay px-2.5 py-0.5 text-[11px] text-secondary"
                      data-testid="home-send-to-chip"
                    >
                      <span>
                        Send to: {sendToLabel(target())}
                        {vm.sendToModel() ? ` · ${vm.sendToModel()}` : ''}
                        <Show when={target() === CODING_TASK_SEND_TO && vm.codingTask()}>
                          {task => (
                            <>
                              {` · ${task().agent}`}
                              {task().repository !== 'none'
                                ? ` · ${vm.launch?.catalog()?.source.repositories.find(r => r.id === task().repository)?.name ?? task().repository}${task().branch ? `@${task().branch}` : ''}`
                                : ''}
                              {vm.launchOptions()?.fleetServer
                                ? ` · on ${vm.launchOptions()!.fleetServer}`
                                : ''}
                            </>
                          )}
                        </Show>
                        <Show when={target() === CODING_TASK_SEND_TO && vm.schedule()}>
                          {state => ` · scheduled ${state().cronExpression} ${state().timezone}`}
                        </Show>
                      </span>
                      <button
                        type="button"
                        class="text-muted hover:text-heading"
                        aria-label="Clear Send to"
                        data-testid="home-send-to-clear"
                        onClick={() => vm.clearSendTo()}
                      >
                        ✕
                      </button>
                    </div>
                  )}
                </Show>
                {/* Keyed on the draft: a message that could not be sent comes back
              into a fresh input instead of being lost. */}
                <Show keyed when={vm.draft()}>
                  {draft => (
                    <InstructionsCard
                      // One composer style on both pages (HOME-31, CARD-1): the task
                      // page's flush card, its input the bordered field; centred
                      // under the intro on a new conversation, docked otherwise.
                      flush
                      initialText={draft.text}
                      onSubmit={text => vm.send(text)}
                      // Ctrl+Enter (⌘+Enter) sends and stays (WHOME-AREQ10);
                      // Enter sends and opens the conversation.
                      {...(vm.conversationId()
                        ? {}
                        : { onSubmitAndStay: (text: string) => vm.sendAndStay(text) })}
                      {...(vm.autocomplete ? { autocomplete: vm.autocomplete } : {})}
                      showModelSelector={false}
                      onOptionsClick={() => vm.openSettings()}
                      placeholder={
                        vm.conversationId() ? 'Reply to the Manager…' : 'Message the Manager…'
                      }
                      disabled={vm.sending()}
                      registerPromptTextarea={el => {
                        input = el;
                        // A message given back lands in a fresh input: keep the focus there.
                        if (draft.text) queueMicrotask(() => el.focus());
                      }}
                    />
                  )}
                </Show>
                <Show when={!vm.conversationId()}>
                  <FiredList vm={vm} />
                </Show>
              </div>
            </Show>
          </section>
        }
        files={<ChangesSidebar vm={vm} />}
      />
      {/* The page status bar, as on the task page: the inbox's ‹ Prev, bell and
          Next › at its right end (operator, 2026-11-18); the inbox draws
          nothing without the app's InboxProvider (tests). */}
      <PageStatusBar testId="home-status-bar" label="Status" trailing={<StatusBarInbox />} />

      <Show when={vm.settingsOpen()}>
        <LaunchOptionsModal
          isOpen
          onClose={() => vm.closeSettings()}
          onApply={options => vm.applySettings(options)}
          sendTo={{
            choices: SEND_TO_CHOICES,
            initial: vm.sendTo() ?? 'auto',
            // WHOME-AREQ4: a coding task's agent, repository and branch.
            ...(vm.launch?.catalog() ? { codingTask: vm.launch.catalog()!.source } : {}),
            ...(vm.codingTask() ? { initialCodingTask: vm.codingTask()! } : {}),
          }}
          // POP-29: Account (from the coding task's agent), Fleet and Scheduling
          // apply to a coding task; Schedule only records the choice, the next
          // message is what is scheduled.
          {...(vm.launch?.fleet() ? { fleet: vm.launch.fleet()! } : {})}
          {...(vm.schedulingVM
            ? {
                schedulingVM: vm.schedulingVM,
                onSchedule: (options: Parameters<typeof vm.applySettings>[0]) =>
                  vm.applySettings(options),
              }
            : {})}
        />
      </Show>
    </div>
  );
}
