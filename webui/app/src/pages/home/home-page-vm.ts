/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's ViewModel (specs/WebUI-PRD.md § Home: the Conversation Page;
 * specs/WebUI-Task-Details-Page.md TDP-AREQ17): the tree, the open Manager
 * conversation, the input's Send to choice and what each click does, decided
 * from its services alone (WTA-AREQ3).
 */

import { createEffect, createMemo, createSignal, on, onCleanup, onMount } from 'solid-js';

import type { LaunchOptions } from '../../components/task-feed/draft/LaunchOptionsModal';

import { DASHBOARD_PATH, DEFAULT_SEND_TO, HOME_PATH, conversationPath } from './config';
import { buildHomeTree } from './home-tree';
import type { HomeServices } from './services';
import type {
  ConversationTurn,
  Initiative,
  ManagerConversation,
  ManagerConversationDetail,
  SendTo,
  TreeSession,
} from './types';

export const SEND_TO_CHOICES: { value: SendTo; label: string }[] = [
  { value: 'auto', label: 'Auto (the router decides)' },
  { value: 'manager', label: 'Manager conversation' },
  { value: 'web-chat', label: 'Web chat' },
  { value: 'coding-task', label: 'Coding task' },
];

export const sendToLabel = (v: SendTo) => SEND_TO_CHOICES.find(c => c.value === v)?.label ?? v;

const message = (error: unknown) => (error instanceof Error ? error.message : String(error));

export function createHomePageVM(
  services: HomeServices,
  params: { conversationId: () => string | undefined },
) {
  const { api } = services;

  const [conversations, setConversations] = createSignal<ManagerConversation[]>();
  const [initiatives, setInitiatives] = createSignal<Initiative[]>();
  const [sessions, setSessions] = createSignal<TreeSession[]>();
  const [detail, setDetail] = createSignal<ManagerConversationDetail>();
  const [pending, setPending] = createSignal<ConversationTurn[]>([]);
  const [error, setError] = createSignal<string>();
  const [notice, setNotice] = createSignal<string>();

  const [expanded, setExpanded] = createSignal<ReadonlySet<string>>(new Set());
  const [historyOpen, setHistoryOpen] = createSignal(false);

  /** The Send to choice made in the dialog; `undefined` until one is made. */
  const [sendTo, setSendTo] = createSignal<SendTo>();
  const [sendToModel, setSendToModel] = createSignal('');
  const [settingsOpen, setSettingsOpen] = createSignal(false);
  const [sending, setSending] = createSignal(false);

  const refreshTree = async () => {
    const [c, i, s] = await Promise.allSettled([
      api.listConversations(),
      api.listInitiatives(),
      api.listSessions(),
    ]);
    if (c.status === 'fulfilled') setConversations(c.value);
    if (i.status === 'fulfilled') setInitiatives(i.value);
    if (s.status === 'fulfilled') setSessions(s.value);
    const failed = [c, i, s].find(r => r.status === 'rejected') as
      | PromiseRejectedResult
      | undefined;
    setError(failed ? message(failed.reason) : undefined);
  };

  const refreshConversation = async () => {
    const id = params.conversationId();
    if (!id) {
      setDetail(undefined);
      return;
    }
    try {
      const d = await api.getConversation(id);
      if (params.conversationId() !== id) return;
      setDetail(d);
      // A pending turn is shown until the server lists it.
      setPending(p => p.filter(t => !d.turns.some(x => x.role === t.role && x.text === t.text)));
    } catch (e) {
      setError(message(e));
    }
  };

  // Reads run in the browser only: the page is client-rendered data.
  onMount(() => {
    void refreshTree();
    if (services.pollMs > 0) {
      const timer = setInterval(() => {
        void refreshTree();
        void refreshConversation();
      }, services.pollMs);
      onCleanup(() => clearInterval(timer));
    }
  });
  createEffect(
    on(params.conversationId, () => {
      setDetail(undefined);
      setPending([]);
      void refreshConversation();
    }),
  );

  const tree = createMemo(() =>
    buildHomeTree({
      conversations: conversations() ?? [],
      initiatives: initiatives() ?? [],
      sessions: sessions() ?? [],
    }),
  );

  const turns = createMemo(() => [...(detail()?.turns ?? []), ...pending()]);
  /** The Manager owes a reply: the last turn is the operator's. */
  const awaitingReply = () => turns().at(-1)?.role === 'operator';

  const followUp = () => {
    // The canned or real reply usually lands within a couple of seconds.
    setTimeout(() => {
      void refreshConversation();
      void refreshTree();
    }, 1_600);
  };

  const send = async (text: string) => {
    const id = params.conversationId();
    setNotice(undefined);
    setSending(true);
    try {
      if (id) {
        setPending(p => [
          ...p,
          { id: `pending-${p.length}`, role: 'operator', text, at: new Date().toISOString() },
        ]);
        await api.sendMessage(id, text);
        await refreshConversation();
        followUp();
        return;
      }
      const target = sendTo() ?? DEFAULT_SEND_TO;
      if (target === 'web-chat' || target === 'coding-task') {
        setNotice(
          `${sendToLabel(target)} from this page is not wired yet; choose Manager conversation or Auto in the settings.`,
        );
        return;
      }
      const model = sendToModel();
      const started = await api.startConversation({ message: text, ...(model ? { model } : {}) });
      setSendTo(undefined);
      setSendToModel('');
      services.navigate(conversationPath(started.id));
      void refreshTree();
      followUp();
    } catch (e) {
      setError(message(e));
    } finally {
      setSending(false);
    }
  };

  const setConversationState = async (settle: boolean) => {
    const id = params.conversationId();
    if (!id) return;
    try {
      await (settle ? api.settleConversation(id) : api.reopenConversation(id));
      await Promise.all([refreshTree(), refreshConversation()]);
    } catch (e) {
      setError(message(e));
    }
  };

  return {
    tree,
    loaded: () => conversations() !== undefined,
    error,
    notice,
    mocked: services.mocked,
    models: () => services.models?.() ?? [],
    changesSidebar: services.changesSidebar,

    conversationId: params.conversationId,
    conversation: detail,
    turns,
    awaitingReply,
    sending,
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

    openFullScreen: () => services.navigate(DASHBOARD_PATH),
    newConversation: () => services.navigate(HOME_PATH),
    openConversation: (id: string) => services.navigate(conversationPath(id)),
    openSession: (id: string) => services.navigate(`/tasks/${encodeURIComponent(id)}`),
  };
}

export type HomePageVM = ReturnType<typeof createHomePageVM>;
