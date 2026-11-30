/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's ViewModel (specs/WebUI-PRD.md § Home: the Conversation Page;
 * specs/WebUI-Task-Details-Page.md TDP-AREQ17): the left sidebar (the shared
 * `WorkspaceSidebarVM`, which highlights the open conversation), the open
 * Manager conversation, the input's Send to choice and what each click does,
 * decided from its services alone (WTA-AREQ3).
 */

import { createEffect, createMemo, createSignal, on, onCleanup, onMount } from 'solid-js';
import { createStore, reconcile } from 'solid-js/store';
import {
  createShownSidebars,
  createSidebarPreference,
} from '@agent-harbor/webui-shared/lib/sidebar-preference';
import { sidebarsStartHidden } from '@agent-harbor/webui-shared/lib/shell-layout';

import type {
  LaunchCodingTaskChoice,
  LaunchOptions,
} from '@agent-harbor/webui-shared/components/task-feed/draft/LaunchOptionsModal';
import {
  CODING_TASK_SEND_TO,
  NO_REPOSITORY_ID,
} from '@agent-harbor/webui-shared/components/task-feed/draft/LaunchOptionsModal';
import { buildDraftTaskRequest } from '@agent-harbor/webui-shared/components/task-feed/draft/draftCardUtils';
import {
  SchedulingVM,
  resolveBrowserTimezone,
  type SchedulingState,
} from '@agent-harbor/webui-shared/viewmodel/scheduling-vm';
import {
  buildScheduledTaskBody,
  scheduledTaskIdOf,
} from '@agent-harbor/webui-shared/viewmodel/scheduled-launch';
import type { FeedbackResponseItem } from '@agent-harbor/rest-client';
import { AutocompleteVM } from '@agent-harbor/webui-shared/viewmodel/autocomplete-vm';

import { createWorkspaceSidebarVM } from '../../components/sidebar/workspace-sidebar-vm';
import { treeSearchCompletions } from '../../components/sidebar/tree-search';
import { DEFAULT_SEND_TO, HOME_PATH, conversationPath } from './config';
import { TaskDetailsLayoutVM } from '@agent-harbor/webui-shared/viewmodel/task-details-layout-vm';
import type { HomeServices } from './services';
import { HomeNotFoundError, HomeProblemError, HomeQuestionsUnavailable } from './types';
import type { SearchCompletion } from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import type { Conversation, SendTo, Turn } from './types';
import type { ConversationTurnLike } from '../../lib/conversation-events';

export const SEND_TO_CHOICES: { value: SendTo; label: string; short?: string }[] = [
  { value: 'auto', label: 'Auto (the router decides)', short: 'Auto' },
  { value: 'manager', label: 'Manager conversation', short: 'Manager' },
  { value: 'web-chat', label: 'Web chat' },
  { value: 'coding-task', label: 'Coding task' },
];

export const sendToLabel = (v: SendTo) => SEND_TO_CHOICES.find(c => c.value === v)?.label ?? v;

const message = (error: unknown) => (error instanceof Error ? error.message : String(error));

/** A settle refused while proposed AREQs wait (409 `conversation-has-waiting`, FM-AREQ46). */
function settleRefusal(error: unknown): string | undefined {
  if (!(error instanceof HomeProblemError) || error.status !== 409) return undefined;
  const waiting = error.problem?.['proposedAreqs'];
  if (!Array.isArray(waiting) || waiting.length === 0) return undefined;
  return `Settle refused: proposed AREQs wait in this conversation (${waiting.join(', ')}).`;
}

/** One message fired from the new-conversation page with Ctrl+Enter (WHOME-AREQ10). */
export interface FiredMessage {
  /** The row's own key (the conversation's id is known only once it started). */
  key: string;
  /** What was sent, kept for Retry. */
  text: string;
  /** The conversation's title once it started; the message until then. */
  title: string;
  /** What it started: a Manager conversation, or a coding task (scheduled or not). */
  kind: 'conversation' | 'coding-task' | 'scheduled-task';
  state: 'sending' | 'started' | 'failed';
  /** The page of what it started, once it started. */
  href?: string;
  error?: string | undefined;
}

/**
 * A Manager conversation's turn as the activity feed draws it: the
 * operator's are the viewer's own (`self`), the Manager's the agent's.
 */
function feedTurn(turn: Turn): ConversationTurnLike {
  return {
    id: turn.seq,
    author: turn.author === 'operator' ? 'self' : turn.author === 'manager' ? 'agent' : 'system',
    text: turn.text,
    at: turn.at,
    // The fork that served a Manager turn (TDP-AREQ17): a chip under the message.
    ...(turn.forkSessionId
      ? {
          links: [
            {
              href: `/tasks/${encodeURIComponent(turn.forkSessionId)}`,
              label: turn.forkSessionId,
              title: 'The fork that served this turn',
            },
          ],
        }
      : {}),
  };
}

/** No agent is configured for a coding task: the message says what to do. */
class NoAgentError extends Error {}

export function createHomePageVM(
  services: HomeServices,
  params: {
    conversationId: () => string | undefined;
    /** The sidebar maximized at first (a story's starting point). */
    expanded?: 'left' | 'right' | null;
  },
) {
  const { api } = services;

  const [detail, setDetail] = createSignal<Conversation>();
  /**
   * Turns sent and not yet listed by the server, with the server's `seq` once
   * it answered. A pending turn's own `seq` is negative, so it never collides.
   */
  const [pending, setPending] = createSignal<{ turn: Turn; serverSeq?: number }[]>([]);
  const [missing, setMissing] = createSignal(false);
  const [notice, setNotice] = createSignal<string>();
  // One error per source, so a later read of one does not clear another's.
  const [conversationError, setConversationError] = createSignal<string>();
  const [actionError, setActionError] = createSignal<string>();
  /** The input's text, given back when a message could not be sent. */
  const [draft, setDraft] = createSignal({ text: '' });

  // The task page's layout (TaskDetailsLayoutVM): the sidebar is its task list,
  // the changes sidebar its files column.
  // Open or closed as the user keeps them on every page (TOP-66, `ui.sidebar.*`);
  // a window too narrow for both beside the centre starts with the page alone,
  // and the width hides them without changing the choice (shell-layout.ts,
  // WUI-SH-12).
  const sidebars = createShownSidebars(
    createSidebarPreference('left'),
    createSidebarPreference('right'),
    sidebarsStartHidden(),
  );
  const treeVisible = sidebars.left.shown;
  const setTreeVisible = sidebars.left.set;
  const changesVisible = sidebars.right.shown;
  const setChangesVisible = sidebars.right.set;
  const [fullWidth, setFullWidth] = createSignal<'left' | 'right' | null>(params.expanded ?? null);
  const layout = () =>
    new TaskDetailsLayoutVM({
      initialTaskListVisible: treeVisible(),
      initialFilesVisible: changesVisible(),
    });

  // The left sidebar, the task page's own: it highlights the open conversation.
  const sidebar = createWorkspaceSidebarVM(services.sidebar, {
    selection: () => {
      const id = params.conversationId();
      return id ? { kind: 'conversation', id } : { kind: 'new' };
    },
    fullWidth: () => fullWidth() === 'left',
  });

  /** The Send to choice made in the dialog; `undefined` until one is made. */
  const [sendTo, setSendTo] = createSignal<SendTo>();
  const [sendToModel, setSendToModel] = createSignal('');
  const [settingsOpen, setSettingsOpen] = createSignal(false);
  const [sending, setSending] = createSignal(false);

  // WHOME-AREQ4 / POP-29: a coding task launched from the input, with what the
  // dialog's Account, Fleet and Scheduling sections chose for it.
  const launch = services.launch;
  const [codingTask, setCodingTask] = createSignal<LaunchCodingTaskChoice>();
  const [launchOptions, setLaunchOptions] = createSignal<LaunchOptions>();
  const schedulingVM = launch
    ? new SchedulingVM({
        validateSchedule: launch.validateSchedule,
        initialTimezone: resolveBrowserTimezone(),
      })
    : undefined;
  const [schedule, setSchedule] = createSignal<SchedulingState | undefined>(undefined);
  if (schedulingVM) {
    const unsubscribe = schedulingVM.subscribe(state =>
      setSchedule(state.enabled ? { ...state } : undefined),
    );
    onCleanup(() => void unsubscribe());
  }

  // FB-8 / HOME-21: the open questions of the conversation's forks, the strip
  // at the top of the centre column, as the task page shows a session's.
  const [questions, setQuestions] = createSignal<FeedbackResponseItem[]>([]);
  const [questionsUnavailable, setQuestionsUnavailable] = createSignal<string>();
  const [openQuestionId, setOpenQuestionId] = createSignal<string | null>(null);
  const [questionError, setQuestionError] = createSignal<{
    id: string;
    message: string;
    response: unknown;
  } | null>(null);
  const [questionRetrying, setQuestionRetrying] = createSignal<string | null>(null);
  let questionsSeq = 0;
  const refreshQuestions = async () => {
    const id = params.conversationId();
    const seq = ++questionsSeq;
    if (!id) {
      setQuestions([]);
      setQuestionsUnavailable(undefined);
      return;
    }
    try {
      const items = await api.listConversationQuestions(id);
      if (seq !== questionsSeq || params.conversationId() !== id) return;
      setQuestions(items);
      setQuestionsUnavailable(undefined);
    } catch (e) {
      if (seq !== questionsSeq) return;
      setQuestions([]);
      // A missing route is a designed state; a 404 on the record is the
      // conversation's own (shown by the page); anything else is said.
      if (e instanceof HomeQuestionsUnavailable) setQuestionsUnavailable(e.message);
      else if (!(e instanceof HomeNotFoundError))
        setQuestionsUnavailable(`The questions could not be read: ${message(e)}`);
    }
  };
  /** Sends an answer; true once the server recorded it. */
  const answerQuestion = async (feedbackId: string, response: unknown): Promise<boolean> => {
    const item = questions().find(q => q.id === feedbackId);
    if (!item) return false;
    try {
      await api.answerQuestion(item, response);
      setQuestionError(null);
      setQuestions(list => list.filter(q => q.id !== feedbackId));
      void refreshQuestions();
      return true;
    } catch (e) {
      setQuestionError({ id: feedbackId, message: message(e), response });
      return false;
    }
  };
  const retryQuestion = async (feedbackId: string): Promise<boolean> => {
    const failed = questionError();
    if (!failed || failed.id !== feedbackId || questionRetrying()) return false;
    setQuestionRetrying(feedbackId);
    try {
      return await answerQuestion(feedbackId, failed.response);
    } finally {
      setQuestionRetrying(null);
    }
  };

  // A read applies only if no later read started meanwhile: a slow poll must
  // not undo a settle that finished after it began.
  let conversationSeq = 0;

  const refreshConversation = async () => {
    const id = params.conversationId();
    const seq = ++conversationSeq;
    if (!id) {
      setDetail(undefined);
      return;
    }
    try {
      const d = await api.getConversation(id);
      if (seq !== conversationSeq || params.conversationId() !== id) return;
      setDetail(d);
      setMissing(false);
      setConversationError(undefined);
      // A pending turn is shown until the server lists the turn it became.
      setPending(p => p.filter(x => !x.serverSeq || !d.turns.some(t => t.seq === x.serverSeq)));
      // Opening a conversation reads its turns (the tree's unread marker).
      if (d.unread) {
        api.markRead(id, d.turns.at(-1)?.seq).then(
          () => void sidebar.refresh(),
          () => undefined,
        );
      }
    } catch (e) {
      if (seq !== conversationSeq) return;
      if (e instanceof HomeNotFoundError) {
        setMissing(true);
        setConversationError(undefined);
      } else setConversationError(message(e));
    }
  };

  const refresh = () =>
    Promise.all([sidebar.refresh(), refreshConversation(), refreshQuestions()]).then(
      () => undefined,
    );

  const timers = new Set<ReturnType<typeof setTimeout>>();
  onCleanup(() => timers.forEach(clearTimeout));

  // Reads run in the browser only: the page is client-rendered data.
  // The sidebar reads and polls the tree itself.
  onMount(() => {
    if (services.pollMs > 0) {
      let inFlight = false;
      const timer = setInterval(() => {
        if (inFlight) return;
        inFlight = true;
        void Promise.all([refreshConversation(), refreshQuestions()]).finally(
          () => (inFlight = false),
        );
      }, services.pollMs);
      onCleanup(() => clearInterval(timer));
    }
  });
  createEffect(
    on(params.conversationId, () => {
      setDetail(undefined);
      setMissing(false);
      setPending([]);
      setConversationError(undefined);
      setActionError(undefined);
      setQuestions([]);
      setQuestionsUnavailable(undefined);
      setOpenQuestionId(null);
      setQuestionError(null);
      void refreshConversation();
      void refreshQuestions();
    }),
  );

  // The chat is a store reconciled by seq: a refresh that brings the same
  // turns keeps the same elements, so scroll, selection and focus stay.
  const [view, setView] = createStore<{ turns: Turn[] }>({ turns: [] });
  createEffect(() =>
    setView(
      'turns',
      reconcile([...(detail()?.turns ?? []), ...pending().map(p => p.turn)], { key: 'seq' }),
    ),
  );

  const turns = () => view.turns;
  /** The turns as the activity feed draws them (`ConversationFeed`). */
  const feedTurns = createMemo(() => view.turns.map(feedTurn));
  /** The Manager owes a reply: the last turn is the operator's. */
  const awaitingReply = () => view.turns.at(-1)?.author === 'operator';

  const followUp = () => {
    // The canned or real reply usually lands within a couple of seconds.
    const timer = setTimeout(() => {
      timers.delete(timer);
      void refresh();
    }, 1_600);
    timers.add(timer);
  };

  let pendingSeq = 0;
  const send = async (text: string) => {
    const id = params.conversationId();
    setNotice(undefined);
    setActionError(undefined);
    if (!id) {
      const target = sendTo() ?? DEFAULT_SEND_TO;
      if (target === CODING_TASK_SEND_TO && launch) {
        await launchCodingTask(text);
        return;
      }
      if (target === 'web-chat' || target === 'coding-task') {
        setNotice(
          `${sendToLabel(target)} from this page is not wired yet; choose Manager conversation or Auto in the settings.`,
        );
        setDraft({ text });
        return;
      }
    }
    setSending(true);
    const pendingSeqNo = -++pendingSeq;
    try {
      if (id) {
        setPending(p => [
          ...p,
          {
            turn: {
              seq: pendingSeqNo,
              author: 'operator',
              text,
              at: new Date().toISOString(),
              forkSessionId: null,
            },
          },
        ]);
        const turn = await api.postTurn(id, text);
        setPending(p =>
          p.map(x => (x.turn.seq === pendingSeqNo ? { ...x, serverSeq: turn.seq } : x)),
        );
        await refreshConversation();
        followUp();
        return;
      }
      // v1 of the conversations API takes no model: the Manager's is configured.
      const started = await api.startConversation({ message: text });
      setSendTo(undefined);
      setSendToModel('');
      services.navigate(conversationPath(started.id));
      void sidebar.refresh();
    } catch (e) {
      setPending(p => p.filter(x => x.turn.seq !== pendingSeqNo));
      // Only where it was typed: after a switch, another conversation's input
      // must not receive it, nor its error.
      if (params.conversationId() === id) {
        setActionError(message(e));
        setDraft({ text });
      }
    } finally {
      setSending(false);
    }
  };

  /**
   * The messages fired with Ctrl+Enter (⌘+Enter) from the new-conversation
   * page, newest first (WHOME-AREQ10, the operator 2026-11-24: "sends the
   * tasks for execution while keeping the user on the same page"). Each
   * shows whether it started, a link to what it started, or why it failed.
   */
  const [fired, setFired] = createSignal<FiredMessage[]>([]);
  let firedSeq = 0;
  const patchFired = (key: string, patch: Partial<FiredMessage>) =>
    setFired(list => list.map(f => (f.key === key ? { ...f, ...patch } : f)));

  const fire = async (key: string, text: string, kind: FiredMessage['kind']) => {
    try {
      if (kind === 'conversation') {
        const started = await api.startConversation({ message: text });
        patchFired(key, {
          state: 'started',
          href: conversationPath(started.id),
          title: started.title || text,
          error: undefined,
        });
        void sidebar.refresh();
      } else {
        // The dialog's choices stay for the next message: rapid fire repeats them.
        const { path, scheduled } = await createCodingTask(text);
        patchFired(key, {
          state: 'started',
          ...(path ? { href: path } : {}),
          kind: scheduled ? 'scheduled-task' : 'coding-task',
          error: undefined,
        });
      }
    } catch (e) {
      patchFired(key, {
        state: 'failed',
        error:
          kind === 'conversation' || e instanceof NoAgentError ? message(e) : launchErrorMessage(e),
      });
    }
  };

  /**
   * Sends without leaving the page (WHOME-AREQ10): on the new-conversation
   * page the message starts its conversation in the background and the input
   * is cleared for the next one; in an open conversation it is a plain send
   * (there is nowhere to go). Several may be in flight at once.
   */
  const sendAndStay = (text: string) => {
    if (params.conversationId()) {
      void send(text);
      return;
    }
    setNotice(undefined);
    setActionError(undefined);
    const target = sendTo() ?? DEFAULT_SEND_TO;
    const coding = target === CODING_TASK_SEND_TO && !!launch;
    if (!coding && (target === 'web-chat' || target === 'coding-task')) {
      setNotice(
        `${sendToLabel(target)} from this page is not wired yet; choose Manager conversation or Auto in the settings.`,
      );
      setDraft({ text });
      return;
    }
    const key = `fired-${++firedSeq}`;
    const kind: FiredMessage['kind'] = coding ? 'coding-task' : 'conversation';
    setFired(list => [{ key, text, title: text, kind, state: 'sending' as const }, ...list]);
    void fire(key, text, kind);
  };

  /**
   * Sends the message as a coding task (WHOME-AREQ4): `POST /api/v1/tasks`
   * with the dialog's agent, repository, branch, Account rows and fleet target,
   * or, with the Scheduling section on, `POST /api/v1/scheduled-tasks` with
   * that task as its target (POP-29). Opens the task's (or the scheduled
   * task's) page; a refusal returns the message to the input with the reason.
   */
  /**
   * Creates the coding task the dialog describes (WHOME-AREQ4): `POST
   * /api/v1/tasks`, or with the Scheduling section on `POST
   * /api/v1/scheduled-tasks` (POP-29). Answers where its page is; throws
   * the refusal, or when no agent is configured.
   */
  const createCodingTask = async (text: string): Promise<{ path?: string; scheduled: boolean }> => {
    const chosen = codingTask();
    const catalog = launch!.catalog();
    const agent = chosen?.agent || catalog?.source.agents[0];
    if (!agent) {
      throw new NoAgentError(
        "Choose the coding task's agent in the settings (no agent is configured on this server).",
      );
    }
    const repositoryId = chosen?.repository ?? NO_REPOSITORY_ID;
    const repo = catalog?.source.repositories.find(r => r.id === repositoryId);
    const options = launchOptions();
    const request = buildDraftTaskRequest({
      prompt: text,
      repository:
        repositoryId === NO_REPOSITORY_ID || !repo
          ? { id: NO_REPOSITORY_ID, name: 'No repository', mode: 'none' }
          : { id: repo.id, name: repo.name, mode: 'git', ...(repo.url ? { url: repo.url } : {}) },
      branch: chosen?.branch || repo?.defaultBranch || 'main',
      agents: [{ type: agent, version: catalog?.versions[agent] ?? 'latest', instances: 1 }],
      ...(options?.extensions ? { extensions: options.extensions } : {}),
      accountChoices: options?.accountChoices ?? [],
      ...(options?.fleetServer
        ? {
            fleet: {
              server: options.fleetServer,
              ...(options.fleetExecutor ? { executor: options.fleetExecutor } : {}),
              requires: options.fleetRequires,
            },
          }
        : {}),
    });
    const scheduled = schedulingVM?.enabled ? schedulingVM.state : undefined;
    if (scheduled) {
      const created = await launch!.createScheduledTask(
        buildScheduledTaskBody({ prompt: text, task: request, state: scheduled }),
      );
      const scheduledId = scheduledTaskIdOf(created);
      return {
        path: scheduledId
          ? `/scheduled-tasks/${encodeURIComponent(scheduledId)}`
          : '/scheduled-tasks',
        scheduled: true,
      };
    }
    const created = await launch!.createTask(request);
    const first = created.session_ids[0];
    void sidebar.refresh();
    return { ...(first ? { path: `/tasks/${encodeURIComponent(first)}` } : {}), scheduled: false };
  };

  /**
   * Sends the message as a coding task (WHOME-AREQ4) and opens the task's
   * (or the scheduled task's) page; a refusal returns the message to the
   * input with the reason.
   */
  const launchCodingTask = async (text: string) => {
    if (!launch) return;
    setSending(true);
    try {
      const { path } = await createCodingTask(text);
      clearSendTo();
      if (path) services.navigate(path);
      else setNotice('The coding task was created; the server named no session for it yet.');
    } catch (e) {
      setActionError(
        e instanceof NoAgentError
          ? e.message
          : `The coding task was not ${schedulingVM?.enabled ? 'scheduled' : 'started'}: ${launchErrorMessage(e)}`,
      );
      setDraft({ text });
    } finally {
      setSending(false);
    }
  };

  const clearSendTo = () => {
    setSendTo(undefined);
    setSendToModel('');
    setCodingTask(undefined);
    setLaunchOptions(undefined);
    schedulingVM?.setEnabled(false);
  };

  const setConversationState = async (settle: boolean) => {
    const id = params.conversationId();
    if (!id) return;
    setActionError(undefined);
    try {
      await (settle ? api.settleConversation(id) : api.reopenConversation(id));
      await refresh();
    } catch (e) {
      setActionError(settleRefusal(e) ?? message(e));
    }
  };

  /**
   * The top bar search's completions (the task page's box, WHOME-AREQ7): the
   * Manager conversations and the sessions whose titles hold every word of
   * the query, read through the page's API, conversations first.
   */
  /**
   * The composer's completion (WAC-AREQ2): a new conversation completes as a
   * new task (no repository named: the server's default for the workspace);
   * an open conversation as a running session, against the fork serving it.
   */
  const autocomplete = services.autocomplete
    ? new AutocompleteVM({
        service: services.autocomplete,
        context: () => {
          const id = params.conversationId();
          const session = detail()?.currentSessionId;
          return id && session ? { mode: 'session', sessionId: session } : { mode: 'new-task' };
        },
      })
    : undefined;
  onCleanup(() => autocomplete?.dispose());

  const searchCompletions = (query: string): Promise<SearchCompletion[]> =>
    treeSearchCompletions(services.api, query);

  return {
    /** The top bar search: its completions, and opening one (its page). */
    searchCompletions,
    /** The composer's autocomplete (WAC-AREQ1); absent without a service. */
    autocomplete,
    openSearchCompletion: (completion: SearchCompletion) => services.navigate(completion.id),
    /** The left sidebar, the same as the task page's. */
    sidebar,
    error: () => actionError() ?? conversationError(),
    notice,
    /** The deployment's note, shown above the chat. */
    deploymentNote: services.notice,
    /** The app menu, as the task page's top bar has it. */
    menuSections: services.menuSections,
    /** The top bar's workspace switcher (its list and template picker). */
    workspaceSwitcher: services.workspaceSwitcher,
    models: () => services.models?.() ?? [],
    /** The changes sidebar's service (RS-AREQ10, Manager scope); absent: its placeholder. */
    changes: services.changes,
    /** Re-reads the tree and the open conversation now. */
    refresh,

    conversationId: params.conversationId,
    conversation: detail,
    /** The open conversation does not exist (any more). */
    missing,
    turns,
    feedTurns,
    awaitingReply,
    sending,
    draft,
    send: (text: string) => void send(text),
    /** Ctrl+Enter (⌘+Enter): send and stay on the page (WHOME-AREQ10). */
    sendAndStay,
    /** What Ctrl+Enter fired from this page, newest first (WHOME-AREQ10). */
    fired,
    /** Sends a failed fired message again, in its row. */
    retryFired: (key: string) => {
      const item = fired().find(f => f.key === key);
      if (!item || item.state !== 'failed') return;
      patchFired(key, { state: 'sending', error: undefined });
      void fire(key, item.text, item.kind === 'conversation' ? 'conversation' : 'coding-task');
    },
    /** Removes a row from the fired list. */
    dismissFired: (key: string) => setFired(list => list.filter(f => f.key !== key)),
    /** Removes the rows of the messages that started. */
    clearFired: () => setFired(list => list.filter(f => f.state !== 'started')),
    settle: () => void setConversationState(true),
    reopen: () => void setConversationState(false),

    layout,
    toggleTree: () => setTreeVisible(v => !v),
    toggleChanges: () => setChangesVisible(v => !v),
    /** The shell hid a sidebar for the width; the user's choice stays. */
    hideSidebar: sidebars.onSidebarHide,
    /** The window is wide enough again: what the width hid shows again. */
    sidebarsFit: sidebars.onSidebarsFit,

    sendTo,
    sendToModel,
    clearSendTo,
    settingsOpen,
    openSettings: () => setSettingsOpen(true),
    closeSettings: () => setSettingsOpen(false),
    applySettings: (options: LaunchOptions) => {
      if (options.sendTo) setSendTo(options.sendTo as SendTo);
      setSendToModel(options.sendToModel ?? '');
      setCodingTask(options.codingTask);
      setLaunchOptions(options);
    },
    /** The coding task the dialog chose, and its launch (POP-29); absent: not offered. */
    launch,
    codingTask,
    launchOptions,
    schedulingVM,
    /** The Scheduling section's state while it is on: the chip says when the task fires. */
    schedule,

    /** The open questions of the conversation's forks (FB-8). */
    questions,
    /** Why the questions cannot be shown (no route on this server, or a read error). */
    questionsUnavailable,
    openQuestionId,
    setOpenQuestionId,
    questionError,
    questionRetrying,
    answerQuestion,
    retryQuestion,
    /** Who asks a question: its fork session. */
    questionAsker: (item: FeedbackResponseItem) =>
      item.sessionId ? `Manager fork ${item.sessionId}` : 'The Manager',

    /**
     * The sidebar shown at the full width (WHOME-AREQ3, the operator's design
     * of 2026-11-18): widening a sidebar reflows it into cards. The top bar's
     * toggles maximize and restore it on a double click (or Shift+Enter).
     */
    fullWidth,
    setFullWidth,
    newConversation: () => services.navigate(HOME_PATH),
    openConversation: (id: string) => services.navigate(conversationPath(id)),
    /** Opens a page by its path (a fired message's conversation or task). */
    openPath: (path: string) => services.navigate(path),
    openSession: (id: string) => services.navigate(`/tasks/${encodeURIComponent(id)}`),
  };
}

export type HomePageVM = ReturnType<typeof createHomePageVM>;

/** A launch refusal in words: the server's detail, else the error's message. */
function launchErrorMessage(error: unknown): string {
  const body = (error as { body?: { message?: string; detail?: string; error?: string } } | null)
    ?.body;
  const apiError = (error as { apiError?: { detail?: string } } | null)?.apiError;
  return (
    body?.message ??
    body?.detail ??
    body?.error ??
    apiError?.detail ??
    (error instanceof Error ? error.message : String(error))
  );
}
