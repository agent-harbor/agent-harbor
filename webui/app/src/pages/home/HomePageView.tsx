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
import { For, Show, createEffect, createSignal, onMount, useContext, type JSX } from 'solid-js';

import { format, t, tn, verbatim } from '@agent-harbor/webui-shared/l10n';

import { InstructionsCard } from '@agent-harbor/webui-shared/components/task-details/InstructionsCard';
import {
  LaunchOptionsModal,
  CODING_TASK_SEND_TO,
} from '@agent-harbor/webui-shared/components/task-feed/draft/LaunchOptionsModal';

import { WorkspaceSidebar } from '../../components/sidebar/WorkspaceSidebar';
import { ChangesSidebar as ReviewSidebar } from '../../components/changes-sidebar/ChangesSidebar';
import { HamburgerMenu } from '../../components/layout/HamburgerMenu';
import {
  ShortcutButton,
  pressKey,
  type StatusBarShortcut,
} from '../../components/layout/status-bar-shortcuts';
import { StatusBarInbox } from '../../components/common/InboxNavigation';
import {
  PageStatusBar,
  StatusBarSlotContext,
} from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';
import { PageTopBar } from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import { SessionSearchBox } from '@agent-harbor/webui-shared/components/task-details/SessionSearchBox';
import {
  TaskDetailsShell,
  TaskDetailsSidebarToggleButton,
} from '@agent-harbor/webui-shared/components/task-details/TaskDetailsShell';
import { ConversationFeed } from '../../components/task-details/ConversationFeed';
import { OpenQuestions } from '../../components/task-details/OpenQuestions';
import { PageTitleCrumbs } from '../../components/layout/PageWorkspaceSwitcher';
import { aroundLink, LINK_MARK } from '../../components/common/message-link';
import { HomeFleetSidebar } from './HomeFleetSidebar';
import { TaskResourceTooltip } from './TaskResourceTooltip';
import { SEND_TO_CHOICES, sendToLabel, type FiredMessage, type HomePageVM } from './home-page-vm';
import type { Conversation } from './types';

/**
 * What Ctrl+Enter (⌘+Enter) fired from the new-conversation page
 * (WHOME-AREQ10, HOME-52/53): hidden before first send; each row renders on
 * one crisp scannable line with (1) leading live status indicator, (2) task
 * slug, and (3) live SSE current activity. Hovering/focusing a started row
 * opens the CoW storage + CPU/RAM weight-shape tooltip.
 */
function FiredStatusIndicator(props: {
  tone: 'sending' | 'active' | 'waiting' | 'completed' | 'failed';
}): JSX.Element {
  return (
    <span
      class="relative flex h-4 w-4 flex-none items-center justify-center"
      aria-hidden="true"
      data-testid="home-fired-status-dot"
      data-live-status={props.tone}
    >
      <Show when={props.tone === 'sending'}>
        <span class="h-3 w-3 animate-spin rounded-full border-2 border-brand border-t-transparent motion-reduce:animate-none" />
      </Show>
      <Show when={props.tone === 'active'}>
        <span class="relative flex h-2 w-2">
          <span class="absolute inline-flex h-full w-full rounded-full bg-status-active opacity-60 motion-safe:animate-ping" />
          <span class="relative inline-flex h-2 w-2 rounded-full bg-status-active" />
        </span>
      </Show>
      <Show when={props.tone === 'waiting'}>
        <span class="h-2 w-2 rounded-full bg-status-waiting" />
      </Show>
      <Show when={props.tone === 'completed'}>
        <span class="font-semibold text-status-success">✓</span>
      </Show>
      <Show when={props.tone === 'failed'}>
        <span class="font-semibold text-status-error">!</span>
      </Show>
    </span>
  );
}

function FiredList(props: { vm: HomePageVM }) {
  const vm = props.vm;
  const started = () => vm.fired().filter(f => f.state === 'started').length;
  const [hovered, setHovered] = createSignal<{ key: string; rect: DOMRect } | null>(null);

  const hoveredItem = (): FiredMessage | undefined => {
    const h = hovered();
    if (!h) return undefined;
    return vm.fired().find(f => f.key === h.key && f.state === 'started');
  };

  const openTooltip = (item: FiredMessage, el: HTMLElement) => {
    if (item.state !== 'started') return;
    vm.ensureFiredMetrics(item.key);
    setHovered({ key: item.key, rect: el.getBoundingClientRect() });
  };

  const closeTooltip = (key: string) => {
    setHovered(cur => (cur?.key === key ? null : cur));
  };

  return (
    <Show when={vm.fired().length > 0}>
      <section
        class="mt-3 rounded-lg border border-bdr-subtle bg-surface-overlay"
        aria-label={format(t`Sent from this page`)}
        data-testid="home-fired"
      >
        <header class="flex items-center gap-2 border-b border-bdr-subtle px-3 py-1.5 text-xs text-secondary">
          <span class="font-medium text-heading">{format(t`Sent from this page`)}</span>
          <span class="tabular-nums">{vm.fired().length}</span>
          <Show when={started() > 0}>
            <button
              type="button"
              class="ms-auto rounded px-1.5 py-0.5 text-xs text-secondary hover:bg-surface-hover hover:text-primary"
              data-testid="home-fired-clear"
              onClick={() => {
                setHovered(null);
                vm.clearFired();
              }}
            >
              {format(t`Clear started`)}
            </button>
          </Show>
        </header>
        <ul class="max-h-48 divide-y divide-bdr-subtle overflow-y-auto" aria-live="polite">
          <For each={vm.fired()}>
            {item => {
              const tone = () => vm.firedLiveTone(item);
              const activity = () => vm.firedStatusLabel(item);
              return (
                <li
                  class="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5 px-3 py-1.5 text-xs transition-colors hover:bg-surface-hover/60"
                  data-testid="home-fired-row"
                  data-state={item.state}
                  data-slug={item.slug}
                  onMouseEnter={e => openTooltip(item, e.currentTarget)}
                  onMouseLeave={() => closeTooltip(item.key)}
                  onFocusIn={e => openTooltip(item, e.currentTarget)}
                  onFocusOut={() => closeTooltip(item.key)}
                >
                  <FiredStatusIndicator tone={tone()} />
                  <Show
                    when={item.state === 'started' && item.href}
                    fallback={
                      <span
                        class="max-w-[44%] flex-none truncate font-mono font-medium text-primary"
                        title={item.text}
                        data-testid="home-fired-slug"
                      >
                        {item.slug}
                      </span>
                    }
                  >
                    {href => (
                      <a
                        href={href()}
                        class="max-w-[44%] flex-none truncate font-mono font-medium text-brand hover:underline"
                        title={item.text}
                        data-testid="home-fired-link"
                        onClick={event => {
                          if (
                            event.metaKey ||
                            event.ctrlKey ||
                            event.shiftKey ||
                            event.button !== 0
                          )
                            return;
                          event.preventDefault();
                          vm.openPath(href());
                        }}
                      >
                        {item.slug}
                      </a>
                    )}
                  </Show>
                  <span class="flex-none text-muted" aria-hidden="true">
                    ·
                  </span>
                  <span
                    class="min-w-0 flex-1 truncate text-secondary"
                    title={activity()}
                    data-testid="home-fired-state"
                  >
                    {activity()}
                  </span>
                  <Show when={item.state === 'failed'}>
                    <button
                      type="button"
                      class="flex-none rounded px-1.5 py-0.5 text-xs text-brand hover:bg-surface-hover"
                      data-testid="home-fired-retry"
                      onClick={() => vm.retryFired(item.key)}
                    >
                      {format(t`Retry`)}
                    </button>
                  </Show>
                  <button
                    type="button"
                    class="flex h-5 w-5 flex-none items-center justify-center rounded text-muted hover:bg-surface-hover hover:text-primary"
                    aria-label={(() => {
                      const title = item.title;
                      return format(
                        t({
                          comment: 'title: the start of a message the operator sent',
                        })`Dismiss ${title}`,
                      );
                    })()}
                    data-testid="home-fired-dismiss"
                    onClick={() => {
                      closeTooltip(item.key);
                      vm.dismissFired(item.key);
                    }}
                  >
                    ✕
                  </button>
                  {/* The reason, on its own line under the slug (HOME-48). */}
                  <Show when={item.state === 'failed'}>
                    <span
                      class="order-last min-w-0 basis-full truncate ps-6 text-status-error-text"
                      title={item.error}
                      data-testid="home-fired-error"
                    >
                      {item.error}
                    </span>
                  </Show>
                </li>
              );
            }}
          </For>
        </ul>
        <Show when={hovered() && hoveredItem()}>
          {item => (
            <TaskResourceTooltip
              anchorRect={hovered()!.rect}
              slug={item().slug}
              targetLabel={item().executionTargetLabel ?? format(t`Your Fleet`)}
              metrics={item().metrics}
              liveActivity={vm.firedStatusLabel(item())}
            />
          )}
        </Show>
      </section>
    </Show>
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
            {props.conversation.origin === 'schedule'
              ? format(t({ comment: 'A conversation started on a schedule' })`Scheduled`)
              : format(t({ comment: 'A conversation started on an external event' })`Event`)}{' '}
            ·{' '}
          </span>
          <Show
            when={event()?.url}
            fallback={
              <span class="text-primary" dir="auto">
                {text()}
              </span>
            }
          >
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
      <h1 class="text-xl font-bold text-heading">{format(t`What should your fleet work on?`)}</h1>
      <p class="max-w-lg text-balance text-sm text-secondary">
        {format(t`Ask a question, state a requirement, or dispatch a task to your fleet.`)}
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
      <h1 class="text-lg font-semibold text-heading">
        {format(t`This conversation no longer exists`)}
      </h1>
      <p class="text-sm text-secondary">
        {format(
          t`It may have been removed, or the link is wrong. Start a new conversation with the Manager.`,
        )}
      </p>
      <button
        type="button"
        class="btn btn-primary mt-2 h-8 px-3 text-sm"
        data-testid="home-conversation-missing-new"
        onClick={() => props.onNewConversation()}
      >
        {format(t`New Conversation`)}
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
      aria-label={format(t`Changes`)}
      data-testid="home-changes-sidebar"
    >
      <Show
        when={props.vm.changes}
        fallback={
          <div class="p-4" data-testid="home-changes-placeholder">
            <h2 class="mb-2 text-xs font-bold tracking-wider text-muted uppercase">
              {format(t`Changes`)}
            </h2>
            <p class="text-xs text-secondary">
              {format(
                t`Nothing to review yet. The AREQs the Manager proposes and its branches' changes appear here.`,
              )}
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
  const inFooterSlot = useContext(StatusBarSlotContext);
  const [isMac, setIsMac] = createSignal(false);

  onMount(() => {
    if (typeof window !== 'undefined') {
      setIsMac(navigator.platform.toUpperCase().indexOf('MAC') >= 0);
    }
  });

  const standaloneSendInBackground: StatusBarShortcut = {
    id: 'send-and-stay',
    get keys() {
      return isMac() ? '⌘Enter' : 'Ctrl+Enter';
    },
    get ariaKeys() {
      return isMac() ? 'Meta+Enter' : 'Control+Enter';
    },
    get label() {
      return format(t`Send in background`);
    },
    run: () => {
      if (input?.isConnected) {
        pressKey(input, { key: 'Enter', code: 'Enter', ctrlKey: !isMac(), metaKey: isMac() });
      }
    },
    keepsFocus: true,
  };

  createEffect(() => {
    if (!vm.conversationId()) input?.focus();
  });

  return (
    <div class="flex h-full min-h-0 flex-col">
      <Title>
        {(() => {
          // The conversation's title, as the Manager or the operator named it.
          const title = vm.conversation()?.title;
          return title
            ? format(
                t({
                  comment: 'title: the conversation’s title; the browser tab’s title',
                })`${title} — Agent Harbor`,
              )
            : format(verbatim('Agent Harbor'));
        })()}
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
              label={format(t`Toggle the conversations and branches sidebar`)}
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
                  ? format(t`Conversation not found`)
                  : (vm.conversation()?.title ?? '…')
                : format(t`New conversation`)
            }
          >
            <Show when={vm.conversation()?.origin && vm.conversation()!.origin !== 'operator'}>
              {/* A meta of the title: 11 px sentence case, the secondary text
                  (WUI-HF-2), not a 10 px uppercase tag. */}
              <span class="shrink-0 text-[11px] text-secondary">
                {(() => {
                  // The origin's kind as the server names it (schedule, event).
                  const origin = vm.conversation()!.origin;
                  return format(
                    t({
                      comment: 'origin: what started the conversation, as the server names it',
                    })`Started by the Manager (${origin})`,
                  );
                })()}
              </span>
            </Show>
            <Show when={vm.conversation()?.currentSessionId}>
              {fork => (
                <a
                  class="shrink-0 font-mono text-[11px] text-secondary hover:text-heading"
                  href={`/tasks/${encodeURIComponent(fork())}`}
                  title={format(t`The fork serving the current turn: its terminal and activity`)}
                  data-testid="home-live-fork"
                >
                  {(() => {
                    // The label is translated; only the session id is laid out
                    // left to right, so the label still follows the page's
                    // direction. The id is drawn between the halves.
                    const id = LINK_MARK;
                    const [before, after] = aroundLink(
                      format(
                        t({
                          comment: 'id: a session id; the session serving the current turn',
                        })`live: ${id}`,
                      ),
                    );
                    return (
                      <>
                        {before}
                        <bdi dir="ltr">{fork()}</bdi>
                        {after}
                      </>
                    );
                  })()}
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
                    {format(t({ ctx: 'verb' })`Settle`)}
                  </button>
                }
              >
                <button
                  type="button"
                  class="btn btn-secondary h-7 px-2 text-xs"
                  data-testid="home-conversation-reopen"
                  onClick={() => vm.reopen()}
                >
                  {format(t({ ctx: 'verb' })`Reopen`)}
                </button>
              </Show>
            </Show>
            {/* The task page's search box (WHOME-AREQ7; specs/Hub-Synced-Session-Search.md,
                HSS4): the hub's sessions and the tree's conversations, the `?`
                filter language, Ctrl/⌘+K and Ctrl/⌘+Shift+K. */}
            <SessionSearchBox
              sources={vm.searchSources}
              {...(vm.searchValues ? { values: vm.searchValues } : {})}
              navigate={vm.openSearchHit}
              bindShortcuts
              testId="session-search"
            />
          </>
        }
        right={
          <TaskDetailsSidebarToggleButton
            side="right"
            label={
              vm.conversationId()
                ? format(t`Toggle the changes sidebar`)
                : format(t`Toggle the fleet sidebar`)
            }
            active={vm.layout().isFilesVisible}
            onClick={() => vm.toggleChanges()}
            maximized={vm.fullWidth() === 'right'}
            otherMaximized={vm.fullWidth() === 'left'}
            onMaximizedChange={maximized => vm.setFullWidth(maximized ? 'right' : null)}
          />
        }
      />
      {/* The task page's shell (TDP-AREQ17): the same collapsible left and right
          sidebars and toggles, with the left sidebar and either the live Fleet
          State Dashboard (on the new-conversation page) or the changes sidebar
          (inside an existing conversation) on the right. */}
      <TaskDetailsShell
        class="min-h-0 flex-1"
        layout={vm.layout()}
        testId="home-page"
        resizable
        expanded={vm.fullWidth()}
        onExpandedChange={vm.setFullWidth}
        onSidebarHide={vm.hideSidebar}
        onSidebarsFit={vm.sidebarsFit}
        sidebarLabels={{ right: vm.conversationId() ? format(t`Changes`) : format(t`Fleet`) }}
        taskList={<WorkspaceSidebar vm={vm.sidebar} />}
        center={
          <section
            class="flex min-h-0 min-w-0 flex-1 flex-col"
            aria-label={format(t`Conversation`)}
            data-testid="home-chat"
          >
            <Show when={vm.deploymentNote}>
              {note => (
                <PageNotice tone="info" role="note" text={note()} testId="home-deployment-note" />
              )}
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
                    text={(() => {
                      const count = vm.conversation()?.waiting.feedbackRequests ?? 0;
                      // Why the questions could not be read: a sentence of its own.
                      const reason = vm.questionsUnavailable() ?? '';
                      return format(
                        tn(
                          '{$count} question waits in this conversation, but they cannot be shown here: {$reason} Answer from the inbox.',
                          '{$count} questions wait in this conversation, but they cannot be shown here: {$reason} Answer from the inbox.',
                          { count, reason },
                          {
                            comment: 'reason: why the questions could not be read, a full sentence',
                          },
                        ),
                      );
                    })()}
                    testId="home-questions-unavailable"
                  />
                </Show>
              </div>
            </Show>

            <div
              class={`flex min-h-0 flex-col ${vm.conversationId() ? 'flex-1' : 'mt-auto flex-none py-2'}`}
              data-testid="home-chat-scroll"
            >
              <Show when={vm.conversationId()} fallback={<NewConversationIntro />}>
                <Show when={vm.missing()}>
                  <ConversationNotFound onNewConversation={vm.newConversation} />
                </Show>
                {/* The turns drawn by the agent activity feed (activity-feed.md,
                    WHOME-AREQ7): its rows, times, marks, follow-the-bottom and
                    Jump to latest; the event the conversation started on leads it. */}
                <Show when={vm.conversation()}>
                  {c => (
                    <ConversationFeed
                      conversationId={c().id}
                      turns={vm.feedTurns()}
                      leading={<OriginEventRow conversation={c()} />}
                      class="min-h-0 flex-1"
                    />
                  )}
                </Show>
                <Show when={vm.awaitingReply()}>
                  <div
                    class="px-3 py-2 text-xs text-muted italic"
                    data-testid="home-awaiting-reply"
                  >
                    {format(t`The Manager is working on it…`)}
                  </div>
                </Show>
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
                        {(() => {
                          const destination = sendToLabel(target());
                          return format(
                            t({
                              comment:
                                'destination: where the next message goes, e.g. Manager or Coding task',
                            })`Send to: ${destination}`,
                          );
                        })()}
                        {/* The model, agent, repository and branch are identifiers: data. */}
                        {vm.sendToModel() ? ` · ${vm.sendToModel()}` : ''}
                        <Show when={target() === CODING_TASK_SEND_TO && vm.codingTask()}>
                          {task => (
                            <>
                              {` · ${task().agent}`}
                              {task().repository !== 'none'
                                ? ` · ${vm.launch?.catalog()?.source.repositories.find(r => r.id === task().repository)?.name ?? task().repository}${task().branch ? `@${task().branch}` : ''}`
                                : ''}
                              {(() => {
                                const server = vm.launchOptions()?.fleetServer;
                                return server
                                  ? ` · ${format(t({ comment: 'server: the fleet server the task runs on' })`on ${server}`)}`
                                  : '';
                              })()}
                            </>
                          )}
                        </Show>
                        <Show when={target() === CODING_TASK_SEND_TO && vm.schedule()}>
                          {state => {
                            // A cron expression and an IANA time zone: data.
                            const cron = state().cronExpression;
                            const timezone = state().timezone;
                            return ` · ${format(
                              t({
                                comment:
                                  'cron: a cron expression; timezone: an IANA time zone name',
                              })`scheduled ${cron} ${timezone}`,
                            )}`;
                          }}
                        </Show>
                      </span>
                      <button
                        type="button"
                        class="text-muted hover:text-heading"
                        aria-label={format(t`Clear Send to`)}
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
                      // One composer style on both pages (HOME-31, HOME-51, CARD-1):
                      // the task page's flush card, its input the bordered field;
                      // centred under the intro on a new conversation, docked otherwise.
                      flush
                      initialText={draft.text}
                      onSubmit={text => vm.send(text)}
                      // Ctrl+Enter (⌘+Enter) sends and stays (WHOME-AREQ10);
                      // Enter sends and opens the conversation.
                      {...(vm.conversationId()
                        ? {}
                        : {
                            onSubmitAndStay: (text: string) => vm.sendAndStay(text),
                            leading: (() => {
                              const target = () => vm.selectedExecutionTarget();
                              return (
                                <Show when={target()}>
                                  {chosen => {
                                    const dotClass = () =>
                                      chosen().verdict === 'fits'
                                        ? 'bg-status-success'
                                        : chosen().verdict === 'fits_tight'
                                          ? 'bg-status-warning'
                                          : 'bg-status-neutral';
                                    const meta = () => {
                                      const a = chosen();
                                      if (
                                        a.target.kind === 'local_fleet' &&
                                        a.estimatedMoreSessions !== undefined
                                      ) {
                                        const count = a.estimatedMoreSessions;
                                        return format(
                                          t({
                                            comment:
                                              '{$count} is how many more sessions fit on the local fleet',
                                          })`~${count} fit`,
                                        );
                                      }
                                      return `${a.target.vcpus} vCPU · ${Math.round(a.target.ramGib)} GiB`;
                                    };
                                    return (
                                      <button
                                        type="button"
                                        class="inline-flex h-7 max-w-[260px] items-center gap-1.5 rounded-md border border-bdr-subtle bg-surface-inset px-2 text-xs text-primary transition-colors hover:border-bdr hover:bg-surface-hover focus-ring"
                                        title={format(
                                          t`Selected execution destination — pick another in the Capacity sidebar`,
                                        )}
                                        data-testid="composer-execution-target"
                                        data-target-id={chosen().target.id}
                                        onClick={() => vm.openCapacitySidebar()}
                                      >
                                        <span
                                          class={`h-2 w-2 flex-none rounded-full ${dotClass()}`}
                                          aria-hidden="true"
                                        />
                                        <span class="truncate font-medium text-heading">
                                          {chosen().target.label}
                                        </span>
                                        <span class="flex-none font-mono text-[11px] tabular-nums text-secondary">
                                          {meta()}
                                        </span>
                                      </button>
                                    );
                                  }}
                                </Show>
                              );
                            })(),
                          })}
                      {...(vm.autocomplete ? { autocomplete: vm.autocomplete } : {})}
                      showModelSelector={false}
                      onOptionsClick={() => vm.openSettings()}
                      placeholder={
                        vm.conversationId()
                          ? format(t`Reply to the Manager…`)
                          : format(t`Message the Manager…`)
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
        files={
          <Show when={vm.conversationId()} fallback={<HomeFleetSidebar vm={vm.fleetSidebar} />}>
            <ChangesSidebar vm={vm} />
          </Show>
        }
      />
      {/* The page status bar, as on the task page: the inbox's ‹ Prev, bell and
          Next › at its right end (operator, 2026-11-18); the inbox draws
          nothing without the app's InboxProvider (tests). When rendered outside
          AppFrame's Footer, show the contextual Send in background shortcut on
          the right side of the new-conversation status bar; inside AppFrame,
          Footer owns the right-side contextual shortcut toolbar. */}
      <PageStatusBar
        testId="home-status-bar"
        label={format(t`Status`)}
        end={
          <Show when={!inFooterSlot && !vm.conversationId() && !vm.missing()}>
            <ShortcutButton shortcut={standaloneSendInBackground} />
          </Show>
        }
        trailing={<StatusBarInbox />}
      />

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
