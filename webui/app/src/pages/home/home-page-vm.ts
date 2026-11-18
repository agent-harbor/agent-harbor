/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's ViewModel (specs/WebUI-PRD.md § Home: the Conversation Page;
 * specs/WebUI-Task-Details-Page.md TDP-AREQ17): the tree, the open Manager
 * conversation, the input's Send to choice and what each click does, decided
 * from its services alone (WTA-AREQ3).
 */

import { createEffect, createSignal, on, onCleanup, onMount } from 'solid-js';
import { createStore, reconcile } from 'solid-js/store';

import type { LaunchOptions } from '../../components/task-feed/draft/LaunchOptionsModal';

import {
  DASHBOARD_PATH,
  DEFAULT_SEND_TO,
  HOME_PATH,
  INITIATIVES_SHOWN,
  conversationPath,
} from './config';
import { TaskDetailsLayoutVM } from '../../viewmodel/task-details-layout-vm';
import { buildHomeTree, type HomeTree } from './home-tree';
import type { HomeServices } from './services';
import { HomeNotFoundError, HomeProblemError } from './types';
import type {
  Conversation,
  ConversationSummary,
  Initiative,
  SendTo,
  TreeSession,
  Turn,
} from './types';

export const SEND_TO_CHOICES: { value: SendTo; label: string }[] = [
  { value: 'auto', label: 'Auto (the router decides)' },
  { value: 'manager', label: 'Manager conversation' },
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

export function createHomePageVM(
  services: HomeServices,
  params: { conversationId: () => string | undefined },
) {
  const { api } = services;

  const [conversations, setConversations] = createSignal<ConversationSummary[]>();
  const [initiatives, setInitiatives] = createSignal<Initiative[]>();
  const [sessions, setSessions] = createSignal<TreeSession[]>();
  const [detail, setDetail] = createSignal<Conversation>();
  const [treeSettled, setTreeSettled] = createSignal(false);
  /**
   * Turns sent and not yet listed by the server, with the server's `seq` once
   * it answered. A pending turn's own `seq` is negative, so it never collides.
   */
  const [pending, setPending] = createSignal<{ turn: Turn; serverSeq?: number }[]>([]);
  const [missing, setMissing] = createSignal(false);
  const [notice, setNotice] = createSignal<string>();
  // One error per source, so a later read of one does not clear another's.
  const [treeError, setTreeError] = createSignal<string>();
  const [conversationError, setConversationError] = createSignal<string>();
  const [actionError, setActionError] = createSignal<string>();
  /** The input's text, given back when a message could not be sent. */
  const [draft, setDraft] = createSignal({ text: '' });

  const [expanded, setExpanded] = createSignal<ReadonlySet<string>>(new Set());
  const [historyOpen, setHistoryOpen] = createSignal(false);
  // The task page's layout (TaskDetailsLayoutVM): the tree is its task list,
  // the changes sidebar its files column.
  const [treeVisible, setTreeVisible] = createSignal(true);
  const [changesVisible, setChangesVisible] = createSignal(true);
  const [fullWidth, setFullWidth] = createSignal<'left' | 'right' | null>(null);
  const layout = () =>
    new TaskDetailsLayoutVM({
      initialTaskListVisible: treeVisible(),
      initialFilesVisible: changesVisible(),
    });
  const [allInitiatives, setAllInitiatives] = createSignal(false);

  /** The Send to choice made in the dialog; `undefined` until one is made. */
  const [sendTo, setSendTo] = createSignal<SendTo>();
  const [sendToModel, setSendToModel] = createSignal('');
  const [settingsOpen, setSettingsOpen] = createSignal(false);
  const [sending, setSending] = createSignal(false);

  // A read applies only if no later read of the same kind started meanwhile:
  // a slow poll must not undo a settle that finished after it began.
  let treeSeq = 0;
  let conversationSeq = 0;

  const refreshTree = async () => {
    const seq = ++treeSeq;
    const [c, i, s] = await Promise.allSettled([
      api.listConversations(),
      api.listInitiatives(),
      api.listSessions(),
    ]);
    // The first reads have answered, one way or the other: the tree stops
    // showing them as loading even when one failed (the error says so).
    setTreeSettled(true);
    if (seq !== treeSeq) return;
    if (c.status === 'fulfilled') setConversations(c.value);
    if (i.status === 'fulfilled') setInitiatives(i.value);
    if (s.status === 'fulfilled') setSessions(s.value);
    const failed = [c, i, s].find(r => r.status === 'rejected') as
      | PromiseRejectedResult
      | undefined;
    setTreeError(failed ? message(failed.reason) : undefined);
  };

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
          () => void refreshTree(),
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

  const refresh = () => Promise.all([refreshTree(), refreshConversation()]).then(() => undefined);

  const timers = new Set<ReturnType<typeof setTimeout>>();
  onCleanup(() => timers.forEach(clearTimeout));

  // Reads run in the browser only: the page is client-rendered data.
  onMount(() => {
    void refreshTree();
    if (services.pollMs > 0) {
      let inFlight = false;
      const timer = setInterval(() => {
        if (inFlight) return;
        inFlight = true;
        void refresh().finally(() => (inFlight = false));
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
      void refreshConversation();
    }),
  );

  // The tree and the chat are stores reconciled by id: a refresh that brings
  // the same records keeps the same rows, so scroll, selection and focus stay.
  const [view, setView] = createStore<{ tree: HomeTree; turns: Turn[] }>({
    tree: buildHomeTree({ conversations: [], initiatives: [], sessions: [] }),
    turns: [],
  });
  createEffect(() =>
    setView(
      'tree',
      reconcile(
        buildHomeTree({
          conversations: conversations() ?? [],
          initiatives: initiatives() ?? [],
          sessions: sessions() ?? [],
        }),
        { key: 'id', merge: true },
      ),
    ),
  );
  createEffect(() =>
    setView(
      'turns',
      reconcile([...(detail()?.turns ?? []), ...pending().map(p => p.turn)], { key: 'seq' }),
    ),
  );

  const turns = () => view.turns;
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
      void refreshTree();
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

  return {
    tree: () => view.tree,
    /** The tree's first reads have all answered (successfully or not). */
    loaded: treeSettled,
    error: () => actionError() ?? conversationError() ?? treeError(),
    notice,
    mocked: services.mocked,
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
    awaitingReply,
    sending,
    draft,
    send: (text: string) => void send(text),
    settle: () => void setConversationState(true),
    reopen: () => void setConversationState(false),

    isExpanded: (id: string) => expanded().has(id),
    toggle: (id: string) =>
      setExpanded(prev => {
        const next = new Set(prev);
        if (next.has(id)) next.delete(id);
        else next.add(id);
        return next;
      }),
    historyOpen,
    toggleHistory: () => setHistoryOpen(v => !v),
    layout,
    toggleTree: () => setTreeVisible(v => !v),
    toggleChanges: () => setChangesVisible(v => !v),
    initiativesShown: INITIATIVES_SHOWN,
    allInitiatives,
    toggleAllInitiatives: () => setAllInitiatives(v => !v),

    sendTo,
    sendToModel,
    clearSendTo: () => {
      setSendTo(undefined);
      setSendToModel('');
    },
    settingsOpen,
    openSettings: () => setSettingsOpen(true),
    closeSettings: () => setSettingsOpen(false),
    applySettings: (options: LaunchOptions) => {
      if (options.sendTo) setSendTo(options.sendTo as SendTo);
      setSendToModel(options.sendToModel ?? '');
    },

    /**
     * The sidebar shown at the full width (WHOME-AREQ3, the operator's design
     * of 2026-11-18): widening a sidebar reflows it into cards.
     */
    fullWidth,
    setFullWidth,
    /** The tree's full-screen button: widen the tree, or narrow it back. */
    openFullScreen: () => setFullWidth(e => (e === 'left' ? null : 'left')),
    toggleChangesFullScreen: () => setFullWidth(e => (e === 'right' ? null : 'right')),
    /** The existing dashboard page (`/dashboard`), told where to return to. */
    openDashboard: () => {
      const id = params.conversationId();
      services.navigate(DASHBOARD_PATH, { fullScreenFrom: id ? conversationPath(id) : HOME_PATH });
    },
    newConversation: () => services.navigate(HOME_PATH),
    openConversation: (id: string) => services.navigate(conversationPath(id)),
    openSession: (id: string) => services.navigate(`/tasks/${encodeURIComponent(id)}`),
  };
}

export type HomePageVM = ReturnType<typeof createHomePageVM>;
