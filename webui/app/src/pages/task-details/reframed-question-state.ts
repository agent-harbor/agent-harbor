/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task page's state for a Manager's reframed question
 * (specs/WebUI-Task-Details-Page.md TDP-AREQ26), part of the page's ViewModel
 * (`createTaskDetailsPageVM` creates it and exposes it as `reframed`): which
 * reframed question is shown, the form the inbox's Next lands on, the asking
 * session's embedded view (shown or not, and on which view), the top bar's
 * Manager-and-asker pair, and what the Manager did with each question. The
 * View only reads these accessors and calls these actions
 * (WebUI-Testing-Architecture.md, "Views draw, ViewModels decide").
 */

import { createEffect, createMemo, createSignal, on, type Accessor } from 'solid-js';
import type { FeedbackResponseItem, InboxItem, SessionStatus } from '@agent-harbor/rest-client';
import type { ActiveAgent } from '@agent-harbor/webui-shared/components/task-details/agent-roles';
import { questionForInboxItem } from '@agent-harbor/webui-shared/viewmodel/feedback-question-vm';
import { hasSession } from '@agent-harbor/webui-shared/viewmodel/inbox-vm';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import type { InboxContextValue } from '../../contexts/InboxContext';
import {
  inboxItemForQuestion,
  originalQuestionOf,
  type ManagerQuestionState,
  type PairedTranscript,
  type SessionViewKind,
} from '../../viewmodel/reframed-question-vm';

export interface ReframedQuestionDeps {
  inbox: InboxContextValue | undefined;
  /** Whether this is the page on screen (a warm page lands on nothing). */
  active: Accessor<boolean>;
  focusedSessionId: Accessor<string | undefined>;
  focusedSessionStatus: Accessor<SessionStatus | undefined>;
  sessionOptions: Accessor<readonly { id: string; status?: string }[]>;
  focusedFeedbackRequests: Accessor<FeedbackResponseItem[]>;
  openFeedbackId: Accessor<string | null>;
  setOpenFeedbackId: (id: string | null) => void;
  feedbackRequestAsker: (item: FeedbackResponseItem) => string;
  managerComposing: Accessor<Readonly<Record<string, string>>>;
  managerProposal: (questionId: string) => unknown;
  activeAgents: Accessor<readonly ActiveAgent[]>;
  /**
   * The page's existing session focus: the live-agents pill's focused agent
   * (`onFocusAgent` / `focusedAgentId`), which the Instructions Card follows.
   * The pair selects through it; there is no second selection state.
   */
  focusedAgentId: Accessor<string | null | undefined>;
  setFocusedAgentId: (id: string) => void;
  /** The centre column's view (GUI, TUI or LLM). */
  centerView: Accessor<SessionViewKind>;
  /**
   * Shows a view of a session on this page: its TUI and LLM views are created
   * the first time (the page's per-session models; nothing for a session the
   * page does not show).
   */
  openView: (sessionId: string, view: SessionViewKind) => void;
}

export function createReframedQuestionState(deps: ReframedQuestionDeps) {
  const { inbox } = deps;
  const inboxItems = (): readonly InboxItem[] => inbox?.items() ?? [];

  // When the inbox's Prev or Next lands on one of this page's questions, its
  // row opens and the strip pages to it (TDP-AREQ22), and its form takes the
  // focus on its first control (TDP-AREQ26 "The form first"). Once per item
  // landed on: the questions may arrive after the page. A Manager's reframed
  // question stands in its original's place in the inbox, so landing on the
  // original's item opens the reframed question.
  let landedOn: string | null = null;
  const [focusFormOf, setFocusFormOf] = createSignal<string | null>(null);
  createEffect(() => {
    const item = inbox?.current();
    // A task page's question belongs to a session's item; a note's item has none.
    if (!item || !hasSession(item) || !deps.active() || !inbox?.arrivedByNavigation()) return;
    if (landedOn === item.id) return;
    const questions = deps.focusedFeedbackRequests();
    const question =
      questions.find(candidate => candidate.reframes?.inboxItemId === item.id)?.id ??
      questionForInboxItem(item, questions);
    if (!question) return;
    landedOn = item.id;
    deps.setOpenFeedbackId(question);
    setFocusFormOf(question);
  });

  // The reframed question shown: the open one, else the one the inbox stands on.
  const reframedShown = createMemo((): FeedbackResponseItem | undefined => {
    const questions = deps.focusedFeedbackRequests();
    const open = questions.find(question => question.id === deps.openFeedbackId());
    if (open) return open.reframes ? open : undefined;
    const item = inbox?.current();
    if (!item) return undefined;
    return questions.find(question => question.reframes?.inboxItemId === item.id);
  });
  // The inbox item a reframed question stands for (its original's).
  const reframedItem = (reframed: FeedbackResponseItem) =>
    inboxItems().find(
      item =>
        item.id === reframed.reframes?.inboxItemId ||
        item.requestId === reframed.id ||
        item.id === reframed.id,
    );
  const original = (reframed: FeedbackResponseItem) =>
    originalQuestionOf(reframed, deps.focusedFeedbackRequests());
  // An async request's agent has likely moved on: the form shows its history.
  const isAsync = (reframed: FeedbackResponseItem) =>
    reframedItem(reframed)?.kind === 'async_feedback';
  // When the agent asked: the original request's creation, else its item's entry.
  const askedAt = (reframed: FeedbackResponseItem): string =>
    original(reframed)?.createdAt ?? reframedItem(reframed)?.enteredAt ?? reframed.createdAt;
  const askerId = (reframed: FeedbackResponseItem): string =>
    reframed.reframes?.sessionId ?? reframed.sessionId ?? '';
  // Whether the asker is the page's focused session, whose viewer can move
  // into the form; on another page (the Manager's own, say) it is not.
  const askerFocused = (reframed: FeedbackResponseItem) =>
    askerId(reframed) === deps.focusedSessionId();
  const askerLabel = (reframed: FeedbackResponseItem): string => {
    const asker = askerId(reframed);
    return deps.feedbackRequestAsker(
      original(reframed) ?? { ...reframed, ...(asker ? { sessionId: asker } : {}) },
    );
  };
  const sessionStatusOf = (id: string): SessionStatus =>
    ((deps.sessionOptions().find(session => session.id === id)?.status as
      | SessionStatus
      | undefined) ??
      (id === deps.focusedSessionId() ? deps.focusedSessionStatus() : undefined) ??
      'running') as SessionStatus;

  // The embedded view reports whether it is shown (not collapsed to its row).
  const [embeddedShown, setEmbeddedShown] = createSignal(false);
  const embeddedOpen = () => {
    const reframed = reframedShown();
    return !!reframed && deps.openFeedbackId() === reframed.id && embeddedShown();
  };
  // The embedded view opens on the view the operator last used, the GUI first.
  const [embeddedView, setEmbeddedView] = createSignal<SessionViewKind>('activity');
  // The embedded view is the asking session's own viewer: its view opens the
  // asker's terminal or LLM traffic.
  createEffect(() => {
    const reframed = reframedShown();
    if (!reframed || !embeddedOpen()) return;
    deps.openView(askerId(reframed), embeddedView());
  });

  // ── The Manager beside the asker: one session focus ──
  // The pair's Manager glyph stands for the Manager's event fork that asks;
  // the pill's focus takes only live agents, so a fork that is not listed is
  // focused through the Manager it belongs to.
  const listed = (id: string | undefined) =>
    !!id && deps.activeAgents().some(agent => agent.id === id);
  const managerFocusId = (reframed: FeedbackResponseItem): string | undefined => {
    if (listed(reframed.sessionId)) return reframed.sessionId;
    return deps.activeAgents().find(agent => agent.role === 'manager')?.id;
  };
  /** The session of the Manager's transcript: the fork that asks. */
  const managerSessionId = () => reframedShown()?.sessionId;
  // Which of the two the focus is on.
  const pairedTranscript = (): PairedTranscript => {
    const reframed = reframedShown();
    const manager = reframed && managerFocusId(reframed);
    return manager && deps.focusedAgentId() === manager ? 'manager' : 'asker';
  };
  const focusSide = (side: PairedTranscript) => {
    const reframed = reframedShown();
    if (!reframed) return;
    if (side === 'manager') {
      const manager = managerFocusId(reframed);
      if (manager) deps.setFocusedAgentId(manager);
      return;
    }
    // The asker, else (an asker no longer live) any other agent than the Manager.
    const asker = askerId(reframed);
    const target = listed(asker)
      ? asker
      : deps.activeAgents().find(agent => agent.id !== managerFocusId(reframed))?.id;
    if (target) deps.setFocusedAgentId(target);
  };
  // While the form shows the asking session the column shows the Manager;
  // when it collapses or closes, the asking agent again (TDP-AREQ26, A). The
  // operator's pick in the pair holds until then.
  createEffect(
    on(
      // The live agents too: the pill's list may arrive after the form opens.
      () => [reframedShown()?.id, embeddedOpen(), deps.activeAgents().length > 0] as const,
      ([id, open, agents], previous) => {
        if (!id && !previous?.[0]) return;
        if (open && (!previous?.[1] || agents !== previous[2])) focusSide('manager');
        else if (!open && previous?.[1]) focusSide('asker');
      },
      { defer: true },
    ),
  );
  const managerTranscriptShown = () => !!reframedShown() && pairedTranscript() === 'manager';
  // The Manager's transcript in the column shows the column's view of the
  // Manager's own session: its terminal and LLM traffic open the first time
  // they are shown (TDP-AREQ26).
  createEffect(() => {
    const manager = managerSessionId();
    if (manager && managerTranscriptShown()) deps.openView(manager, deps.centerView());
  });

  // The page's own viewer of the asking session (its one feed, terminal and
  // LLM view) moves into the form while the form shows the asker and the
  // column the Manager; it moves back when the form closes or the operator
  // picks the asker's transcript. Never a second viewer of the same session.
  const viewerInForm = () => {
    const reframed = reframedShown();
    return (
      !!reframed && askerFocused(reframed) && embeddedOpen() && pairedTranscript() === 'manager'
    );
  };
  const askedAtMs = (reframed: FeedbackResponseItem): number | undefined => {
    const at = Date.parse(askedAt(reframed));
    return Number.isFinite(at) ? at : undefined;
  };
  // In the form the viewer is scrolled to the asking question; an async
  // request's terminal is shown as it was then (its agent has moved on).
  const viewerMoment = () => {
    const reframed = reframedShown();
    return reframed && viewerInForm() ? askedAtMs(reframed) : undefined;
  };
  const viewerTerminalMoment = () => {
    const reframed = reframedShown();
    return reframed && viewerInForm() && isAsync(reframed) ? askedAtMs(reframed) : undefined;
  };
  // The top bar's pair while a reframed question is shown. With no live
  // Manager there is nothing to pair: the pill shows only the asker, and the
  // focus never moves to a Manager, so the asker's viewer stays in the column.
  const pair = () => {
    const reframed = reframedShown();
    const asker = reframed && askerId(reframed);
    if (!reframed || !asker || !managerFocusId(reframed)) return undefined;
    const label = askerLabel(reframed);
    const listedAgent = (id: string) => deps.activeAgents().find(agent => agent.id === id);
    const askerAgent: ActiveAgent = listedAgent(asker) ?? {
      id: asker,
      role: 'implementation',
      label,
      status: 'completed',
    };
    const managerAgent: ActiveAgent = {
      ...(listedAgent(reframed.sessionId ?? '') ?? {
        id: reframed.sessionId ?? 'manager',
        label: format(t({ comment: 'The Manager agent' })`Manager`),
        status: 'running' as const,
      }),
      role: 'manager',
    };
    return {
      manager: managerAgent,
      asker: askerAgent,
      askerLabel: label,
      selected: pairedTranscript(),
      onSelect: focusSide,
    };
  };

  // What the Manager did with each question, from the inbox's audit, and what
  // this page knows of a fork composing for it.
  const managerState = (item: FeedbackResponseItem): ManagerQuestionState | undefined => {
    const disposition = inboxItemForQuestion(item.id, inboxItems())?.managerDisposition;
    const composing = deps.managerComposing()[item.id] !== undefined;
    const proposal = deps.managerProposal(item.id);
    const reframedBy = deps
      .focusedFeedbackRequests()
      .some(question => question.reframes && original(question)?.id === item.id);
    if (!disposition && !composing && proposal === undefined && !reframedBy) return undefined;
    return {
      ...(disposition ? { disposition } : {}),
      ...(composing ? { composing } : {}),
      ...(proposal !== undefined ? { proposal } : {}),
      ...(reframedBy ? { reframedBy } : {}),
    };
  };
  return {
    focusFormOf,
    /** The landed-on form took the focus (or had no control to take it). */
    formFocusHandled: () => setFocusFormOf(null),
    reframedShown,
    /** The original question's text from the inbox, when it is no open request here. */
    originalText: (reframed: FeedbackResponseItem) => reframedItem(reframed)?.question,
    isAsync,
    askedAt,
    askerId,
    askerFocused,
    askerLabel,
    sessionStatusOf,
    embeddedShown,
    setEmbeddedShown,
    embeddedOpen,
    embeddedView,
    setEmbeddedView,
    managerTranscriptShown,
    managerSessionId,
    viewerInForm,
    viewerMoment,
    viewerTerminalMoment,
    pair,
    managerState,
  };
}

export type ReframedQuestionState = ReturnType<typeof createReframedQuestionState>;
