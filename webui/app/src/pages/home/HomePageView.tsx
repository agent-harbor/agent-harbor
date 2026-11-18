/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page (specs/WebUI-PRD.md § Home: the Conversation Page): the tree
 * on the left, the Manager conversation as a chat in the middle with an input
 * that names no model or repository, and the changes sidebar on the right
 * (WHOME-AREQ1..WHOME-AREQ6, TDP-AREQ17). Renders only from its ViewModel and
 * from components (WTA-AREQ3).
 */

import { Title } from '@solidjs/meta';
import { For, Show, createEffect, on, type JSX } from 'solid-js';

import { InstructionsCard } from '../../components/task-details/InstructionsCard';
import { LaunchOptionsModal } from '../../components/task-feed/draft/LaunchOptionsModal';

import { HomeTree } from '../../components/home/HomeTree';
import { ChangesSidebar as ReviewSidebar } from '../../components/changes-sidebar/ChangesSidebar';
import { HamburgerMenu } from '../../components/layout/HamburgerMenu';
import { InboxNavigation } from '../../components/common/InboxNavigation';
import {
  PageTopBar,
  TopBarIconButton,
} from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import {
  TaskDetailsShell,
  TaskDetailsSidebarToggleButton,
} from '../../components/task-details/TaskDetailsShell';
import { ConversationTurnCard } from '../../components/task-details/ConversationTurnCard';
import { PageWorkspaceSwitcher } from '../../components/layout/PageWorkspaceSwitcher';
import { SEND_TO_CHOICES, sendToLabel, type HomePageVM } from './home-page-vm';
import type { Turn as TurnRecord } from './types';

const AUTHOR_LABEL: Record<TurnRecord['author'], string> = {
  operator: 'You',
  manager: 'Manager',
  system: 'System',
};

/** A Manager conversation's turn: the task page's chat turn, with the fork that served it. */
function Turn(props: { turn: TurnRecord }) {
  return (
    <div
      data-turn={props.turn.seq}
      data-role={props.turn.author}
      data-pending={props.turn.seq < 0 ? '' : undefined}
    >
      <ConversationTurnCard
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

function NewConversationIntro() {
  return (
    <div
      class="flex flex-1 flex-col items-center justify-center gap-2 text-center"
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
              AREQs to approve, feedback requests and the changes of the Manager's branches appear
              here (the changes sidebar, coming from the ux-changes track).
            </p>
          </div>
        }
      >
        {api => (
          <ReviewSidebar
            api={api()}
            scope={scope()}
            onOpenConversation={props.vm.openConversation}
            onOpenSession={props.vm.openSession}
            class="min-h-0 flex-1"
          />
        )}
      </Show>
    </aside>
  );
}

export function HomePageView(props: { vm: HomePageVM }): JSX.Element {
  const vm = props.vm;
  let scroller: HTMLDivElement | undefined;
  let input: HTMLTextAreaElement | undefined;

  // Follow new turns only while the reader is at the bottom: a refresh that
  // brings nothing new, or a reader scrolled up to an older turn, is left alone.
  let atBottom = true;
  const onScroll = () => {
    if (scroller)
      atBottom = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 80;
  };
  createEffect(
    on(
      () => vm.turns().length,
      (count, previous) => {
        if (scroller && (previous === undefined || count > previous) && atBottom)
          scroller.scrollTop = scroller.scrollHeight;
      },
    ),
  );
  createEffect(on(vm.conversationId, () => (atBottom = true)));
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
              label="Toggle the conversations and initiatives tree"
              active={vm.layout().isTaskListVisible}
              onClick={() => vm.toggleTree()}
            />
            <Show when={vm.menuSections}>
              {sections => <HamburgerMenu sections={sections()()} isActive={() => false} />}
            </Show>
          </>
        }
        crumbs={
          <div class="flex min-w-0 items-center gap-2">
            {/* The workspace switcher leads the crumbs, as on the task page. */}
            <div class="flex flex-none items-center gap-1">
              <PageWorkspaceSwitcher services={vm.workspaceSwitcher} separator />
            </div>
            <h1 class="min-w-0 truncate text-sm font-semibold text-heading">
              {vm.conversationId() ? (vm.conversation()?.title ?? '…') : 'New conversation'}
            </h1>
            <Show when={vm.conversation()?.origin && vm.conversation()!.origin !== 'operator'}>
              <span class="shrink-0 text-[10px] text-muted uppercase">
                started by the Manager ({vm.conversation()!.origin})
              </span>
            </Show>
            <Show when={vm.conversation()?.currentSessionId}>
              {fork => (
                <a
                  class="shrink-0 font-mono text-[10px] text-secondary hover:text-heading"
                  href={`/tasks/${encodeURIComponent(fork())}`}
                  title="The fork serving the current turn: its terminal and activity"
                  data-testid="home-live-fork"
                >
                  live: {fork()}
                </a>
              )}
            </Show>
          </div>
        }
        actions={
          <>
            {/* The inbox's ‹ Prev, Next › and bell, as on the task page; it draws
                nothing without the app's InboxProvider (Storybook, tests). */}
            <InboxNavigation />
            <Show when={vm.conversation()}>
              <Show
                when={vm.conversation()?.state === 'settled'}
                fallback={
                  <button
                    type="button"
                    class="h-7 rounded border border-bdr px-2 text-[11px] text-secondary hover:text-heading"
                    data-testid="home-conversation-settle"
                    onClick={() => vm.settle()}
                  >
                    Settle
                  </button>
                }
              >
                <button
                  type="button"
                  class="h-7 rounded border border-bdr px-2 text-[11px] text-secondary hover:text-heading"
                  data-testid="home-conversation-reopen"
                  onClick={() => vm.reopen()}
                >
                  Reopen
                </button>
              </Show>
            </Show>
            <TopBarIconButton
              label="Changes at the full width"
              pressed={vm.fullWidth() === 'right'}
              testId="home-changes-fullscreen"
              onClick={() => vm.toggleChangesFullScreen()}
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
          </>
        }
        right={
          <TaskDetailsSidebarToggleButton
            side="right"
            label="Toggle the changes sidebar"
            active={vm.layout().isFilesVisible}
            onClick={() => vm.toggleChanges()}
          />
        }
      />
      {/* The task page's shell (TDP-AREQ17): the same collapsible left and right
          sidebars and toggles, with the home tree and the changes sidebar in them. */}
      <TaskDetailsShell
        class="min-h-0 flex-1"
        layout={vm.layout()}
        testId="home-page"
        taskListAlwaysVisible
        filesAlwaysVisible
        resizable
        expanded={vm.fullWidth()}
        onExpandedChange={vm.setFullWidth}
        taskList={
          <HomeTree
            tree={vm.tree()}
            selectedConversationId={vm.conversationId()}
            isExpanded={vm.isExpanded}
            onToggle={vm.toggle}
            historyOpen={vm.historyOpen()}
            onToggleHistory={vm.toggleHistory}
            initiativesShown={vm.initiativesShown}
            allInitiatives={vm.allInitiatives()}
            onToggleAllInitiatives={vm.toggleAllInitiatives}
            onNewConversation={vm.newConversation}
            onOpenConversation={vm.openConversation}
            onOpenSession={vm.openSession}
            onFullScreen={vm.openFullScreen}
            loading={!vm.loaded()}
          />
        }
        center={
          <section
            class="flex min-h-0 min-w-0 flex-1 flex-col"
            aria-label="Conversation"
            data-testid="home-chat"
          >
            <Show when={vm.deploymentNote}>
              <div
                class="border-b border-sky-500/30 bg-sky-500/10 px-4 py-1 text-[11px] text-sky-300"
                role="note"
                data-testid="home-deployment-note"
              >
                {vm.deploymentNote}
              </div>
            </Show>
            <Show when={vm.mocked().length > 0}>
              <div
                class="border-b border-amber-500/30 bg-amber-500/10 px-4 py-1 text-[11px] text-amber-300"
                data-testid="home-mock-badge"
              >
                Fixture data (the server has no route yet): {vm.mocked().join(', ')}
              </div>
            </Show>
            <Show when={vm.error()}>
              <div
                class="border-b border-red-500/30 bg-red-500/10 px-4 py-1 text-[11px] text-red-300"
                role="alert"
              >
                {vm.error()}
              </div>
            </Show>

            <div
              ref={scroller}
              onScroll={onScroll}
              class="flex flex-1 flex-col overflow-y-auto px-4 py-4"
            >
              <Show when={vm.conversationId()} fallback={<NewConversationIntro />}>
                <Show when={vm.missing()}>
                  <div
                    class="mx-auto mt-8 max-w-md text-center text-sm text-secondary"
                    data-testid="home-conversation-missing"
                  >
                    This conversation does not exist, or no longer does. Start a new one from the
                    tree.
                  </div>
                </Show>
                <div class="mx-auto flex w-full max-w-3xl flex-col gap-3">
                  <For each={vm.turns()}>{turn => <Turn turn={turn} />}</For>
                  <Show when={vm.awaitingReply()}>
                    <div class="text-xs text-muted italic" data-testid="home-awaiting-reply">
                      The Manager is working on it…
                    </div>
                  </Show>
                </div>
              </Show>
            </div>

            <div class="mx-auto w-full max-w-3xl px-4 pb-4">
              <Show when={vm.notice()}>
                <p class="mb-2 text-xs text-amber-300" role="status">
                  {vm.notice()}
                </p>
              </Show>
              <Show when={vm.sendTo()}>
                {target => (
                  <div
                    class="mb-2 inline-flex items-center gap-2 rounded-full border border-bdr bg-surface-overlay px-2.5 py-0.5 text-[11px] text-secondary"
                    data-testid="home-send-to-chip"
                  >
                    <span>
                      Send to: {sendToLabel(target())}
                      {vm.sendToModel() ? ` · ${vm.sendToModel()}` : ''}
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
                    initialText={draft.text}
                    onSubmit={text => vm.send(text)}
                    showModelSelector={false}
                    onOptionsClick={() => vm.openSettings()}
                    placeholder={
                      vm.conversationId()
                        ? 'Reply to the Manager… (Ctrl+Enter)'
                        : 'Message the Manager… (Ctrl+Enter)'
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
            </div>
          </section>
        }
        files={<ChangesSidebar vm={vm} />}
      />

      <Show when={vm.settingsOpen()}>
        <LaunchOptionsModal
          isOpen
          title="Advanced Launch Task"
          onClose={() => vm.closeSettings()}
          onApply={options => vm.applySettings(options)}
          sendTo={{
            choices: SEND_TO_CHOICES,
            initial: vm.sendTo() ?? 'auto',
          }}
        />
      </Show>
    </div>
  );
}
