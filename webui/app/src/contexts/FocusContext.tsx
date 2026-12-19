/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import {
  Component,
  JSX,
  createContext,
  createSignal,
  useContext,
  createMemo,
  onMount,
} from 'solid-js';

import type { DraftTask, Session } from '../lib/api';
import { getLiveStore, type LiveStore } from '~/state/live-store';
import type { FocusState } from '@agent-harbor/webui-shared/state/types/index';
import { scrollIntoView } from '@agent-harbor/webui-shared/lib/motion';
import { format, t } from '@agent-harbor/webui-shared/l10n';

/**
 * The task list's keyboard region in TaskFeed. It is found by its
 * `data-task-list-navigation` marker; until TaskFeed carries the marker, by
 * the accessible name TaskFeed gives it, which is localized, so the selector
 * formats the same English message.
 */
const taskListRegion = (): Element | null => {
  const marked = document.querySelector('[data-task-list-navigation]');
  if (marked) return marked;
  const label = format(t`Task list navigation`);
  return document.querySelector(`[aria-label="${CSS.escape(label)}"]`);
};

const DEFAULT_FOCUS_STATE: FocusState = {
  focusedElement: 'none',
};

interface FocusContextValue {
  focusState: () => FocusState;
  setDraftFocus: (draftId: string, agentCount?: number) => void;
  setSessionFocus: (sessionId: string) => void;
  updateDraftAgentCount: (draftId: string, agentCount: number) => void;
  clearFocus: () => void;
  isDraftFocused: (draftId: string) => boolean;
  isSessionFocused: (sessionId: string) => boolean;
  keyboardSelectedIndex: () => number;
  setKeyboardSelectedIndex: (index: number) => void;
  handleKeyboardNavigation: (event: KeyboardEvent) => void;
  getActiveDescendantId: () => string | undefined;
  registerCollections: (collections: {
    drafts: () => DraftTask[];
    sessions: () => Session[];
    onDraftFocus?: (draftId: string) => void;
    onSessionFocus?: (sessionId?: string) => void;
  }) => void;
}

export const FocusContext = createContext<FocusContextValue>();

export const FocusProvider: Component<{ children: JSX.Element }> = props => {
  // Preserve focus changes made while the client-only LiveStore is still
  // loading. SSR controls are interactive as soon as hydration completes, so
  // dropping an early textarea focus would leave context-sensitive footer
  // actions in their default state.
  const [pendingFocusState, setPendingFocusState] = createSignal<FocusState>();

  const applyFocusState = (target: LiveStore, state: FocusState) => {
    switch (state.focusedElement) {
      case 'draft-textarea':
        target.setDraftFocus(state.focusedDraftId!, state.focusedDraftAgentCount);
        break;
      case 'session-card':
        target.setSessionFocus(state.focusedSessionId!);
        break;
      case 'modal':
        target.setModalFocus(state.focusedModalId!);
        break;
      case 'none':
        target.clearFocus();
        break;
    }
  };

  // Load LiveStore after hydration. A createResource fetcher that returns
  // undefined during SSR can hydrate with that cached value and never run the
  // client-only initializer.
  const [store, setStore] = createSignal<LiveStore>();

  onMount(async () => {
    try {
      const target = await getLiveStore();
      const pending = pendingFocusState();
      if (pending) {
        applyFocusState(target, pending);
      }
      setStore(target);
    } catch (error) {
      console.error('[FocusContext] LiveStore initialization failed:', error);
    }
  });

  // Reactivity trigger to force recomputation when LiveStore focus changes
  const [focusTrigger, setFocusTrigger] = createSignal(0);

  // Derive focus state from LiveStore (single source of truth)
  const focusState = createMemo(() => {
    focusTrigger(); // Subscribe to trigger
    return store()?.getFocusState() ?? pendingFocusState() ?? DEFAULT_FOCUS_STATE;
  });

  // UI-specific state (keyboard navigation index)
  const [keyboardSelectedIndex, setKeyboardSelectedIndex] = createSignal(-1);
  const [draftsAccessor, setDraftsAccessor] = createSignal<() => DraftTask[]>(() => []);
  const [sessionsAccessor, setSessionsAccessor] = createSignal<() => Session[]>(() => []);

  const noopDraftFocus = (_draftId: string) => {};
  const noopSessionFocus = (_sessionId?: string) => {};

  const [draftFocusCallback, setDraftFocusCallback] =
    createSignal<(draftId: string) => void>(noopDraftFocus);
  const [sessionFocusCallback, setSessionFocusCallback] =
    createSignal<(sessionId?: string) => void>(noopSessionFocus);

  const updateFocusState = (next: FocusState) => {
    const target = store();
    if (target) {
      applyFocusState(target, next);
      setPendingFocusState(undefined);
    } else {
      setPendingFocusState(next);
    }
    // Trigger reactivity to update derived focusState
    setFocusTrigger(prev => prev + 1);
  };

  const setDraftFocus = (draftId: string, agentCount?: number) => {
    updateFocusState({
      focusedElement: 'draft-textarea',
      focusedDraftId: draftId,
      ...(agentCount !== undefined ? { focusedDraftAgentCount: agentCount } : {}),
    });
  };

  const setSessionFocus = (sessionId: string) => {
    updateFocusState({ focusedElement: 'session-card', focusedSessionId: sessionId });
  };

  const clearFocus = () => {
    updateFocusState(DEFAULT_FOCUS_STATE);
  };

  const isDraftFocused = (draftId: string) => {
    const state = focusState();
    return state.focusedElement === 'draft-textarea' && state.focusedDraftId === draftId;
  };

  const isSessionFocused = (sessionId: string) => {
    const state = focusState();
    return state.focusedElement === 'session-card' && state.focusedSessionId === sessionId;
  };

  const updateDraftAgentCount = (draftId: string, agentCount: number) => {
    // Update agent count through LiveStore if draft is focused
    const currentFocus = store()?.getFocusState() ?? pendingFocusState();
    if (
      currentFocus?.focusedElement === 'draft-textarea' &&
      currentFocus?.focusedDraftId === draftId
    ) {
      setDraftFocus(draftId, agentCount);
    }
  };

  const registerCollections: FocusContextValue['registerCollections'] = ({
    drafts,
    sessions,
    onDraftFocus,
    onSessionFocus,
  }) => {
    setDraftsAccessor(() => drafts);
    setSessionsAccessor(() => sessions);
    setDraftFocusCallback(() => onDraftFocus ?? noopDraftFocus);
    setSessionFocusCallback(() => onSessionFocus ?? noopSessionFocus);
  };

  const contextValue: FocusContextValue = {
    focusState,
    setDraftFocus,
    setSessionFocus,
    updateDraftAgentCount,
    clearFocus,
    isDraftFocused,
    isSessionFocused,
    keyboardSelectedIndex,
    setKeyboardSelectedIndex,
    handleKeyboardNavigation: event => {
      const draftList = draftsAccessor()();
      const sessionList = sessionsAccessor()();
      const totalItems = draftList.length + sessionList.length;
      if (totalItems === 0) return;

      const currentIndex = keyboardSelectedIndex();

      const scrollCardIntoView = (index: number) => {
        if (typeof window === 'undefined') return;

        let cardElement: Element | null = null;
        if (index < draftList.length) {
          const draftCards = document.querySelectorAll('[data-testid="draft-task-card"]');
          cardElement = draftCards[index] || null;
        } else {
          const sessionIndex = index - draftList.length;
          const sessionCards = document.querySelectorAll('[data-testid="task-card"]');
          cardElement = sessionCards[sessionIndex] || null;
        }

        scrollIntoView(cardElement, {
          block: 'nearest',
          inline: 'nearest',
        });
      };

      switch (event.key) {
        case 'ArrowDown': {
          event.preventDefault();
          const nextIndex = currentIndex < totalItems - 1 ? currentIndex + 1 : 0;
          setKeyboardSelectedIndex(nextIndex);

          const keyboardNavEl = taskListRegion();
          keyboardNavEl?.setAttribute('data-keyboard-index', nextIndex.toString());

          if (nextIndex < draftList.length) {
            const nextDraft = draftList[nextIndex];
            if (nextDraft) {
              setDraftFocus(nextDraft.id);
              draftFocusCallback()?.(nextDraft.id);
            }
            sessionFocusCallback()?.(undefined);
          } else {
            const sessionIndex = nextIndex - draftList.length;
            const session = sessionList[sessionIndex];
            if (session) {
              setSessionFocus(session.id);
              sessionFocusCallback()?.(session.id);
            } else {
              sessionFocusCallback()?.(undefined);
            }
          }

          scrollCardIntoView(nextIndex);
          break;
        }

        case 'ArrowUp': {
          event.preventDefault();
          const prevIndex = currentIndex > 0 ? currentIndex - 1 : totalItems - 1;
          setKeyboardSelectedIndex(prevIndex);

          const keyboardNavEl = taskListRegion();
          keyboardNavEl?.setAttribute('data-keyboard-index', prevIndex.toString());

          if (prevIndex < draftList.length) {
            const prevDraft = draftList[prevIndex];
            if (prevDraft) {
              setDraftFocus(prevDraft.id);
              draftFocusCallback()?.(prevDraft.id);
            }
            sessionFocusCallback()?.(undefined);
          } else {
            const sessionIndex = prevIndex - draftList.length;
            const session = sessionList[sessionIndex];
            if (session) {
              setSessionFocus(session.id);
              sessionFocusCallback()?.(session.id);
            } else {
              sessionFocusCallback()?.(undefined);
            }
          }

          scrollCardIntoView(prevIndex);
          break;
        }

        case 'Enter': {
          event.preventDefault();
          if (currentIndex >= draftList.length && currentIndex < totalItems) {
            const sessionIndex = currentIndex - draftList.length;
            const session = sessionList[sessionIndex];
            if (session) {
              setSessionFocus(session.id);
              sessionFocusCallback()?.(session.id);
            }
          }
          break;
        }
      }
    },
    getActiveDescendantId: () => {
      const currentIndex = keyboardSelectedIndex();
      if (currentIndex < 0) return undefined;

      const draftList = draftsAccessor()();
      if (currentIndex < draftList.length) {
        const draft = draftList[currentIndex];
        return draft ? `draft-task-${draft.id}` : undefined;
      }

      const sessionList = sessionsAccessor()();
      const sessionIndex = currentIndex - draftList.length;
      const session = sessionList[sessionIndex];
      return session ? `task-${session.id}` : undefined;
    },
    registerCollections,
  };

  return <FocusContext.Provider value={contextValue}>{props.children}</FocusContext.Provider>;
};

export const useFocus = (): FocusContextValue => {
  const context = useContext(FocusContext);
  if (!context) {
    throw new Error('useFocus must be used within a FocusProvider');
  }
  return context;
};
