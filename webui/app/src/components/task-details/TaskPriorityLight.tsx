/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task details page's priority light, connected to the inbox
 * (specs/WebUI-Task-Details-Page.md, TDP-AREQ5). It shows the focused
 * session's level and sets it through the inbox context, which owns the
 * priority API and keeps the inbox order in step. It also takes over the keys
 * `1` to `4` (urgent to low) that the inbox strip used to handle, while no
 * text field has focus; digits typed into an answer field change nothing.
 */

import { createEffect, createSignal, onCleanup, onMount, type Accessor } from 'solid-js';

import { SESSION_PRIORITIES, type SessionPriority } from '@agent-harbor/rest-client';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { isTextEntry, useInbox } from '../../contexts/InboxContext';
import { PriorityLight } from './PriorityLight';

export interface TaskPriorityLightProps {
  sessionId: string;
  /** The session's level as the session record has it. */
  priority: SessionPriority | undefined;
  /** Whether the page is on screen; a warm page binds no keys (TDP-AREQ1). */
  active?: boolean;
  /**
   * The level and its setter, when the page keeps the level itself (so every
   * place that shows it agrees).
   */
  state?: SessionPriorityState;
  /** The breadcrumb's 24 px size. */
  compact?: boolean;
}

/** The focused session's level as the page shows it, and the way to change it. */
export interface SessionPriorityState {
  priority: Accessor<SessionPriority | undefined>;
  /** Sets the level through the inbox; resolves with the level the server confirmed. */
  change: (level: SessionPriority) => Promise<SessionPriority>;
  /** Whether a change can be made (the inbox context is there). */
  available: Accessor<boolean>;
}

/**
 * The level of `sessionId` as the inbox has it, else as the session record has
 * it, and the last level the server confirmed for a change made here.
 */
export function createSessionPriority(
  sessionId: Accessor<string | undefined>,
  recorded: Accessor<SessionPriority | undefined>,
): SessionPriorityState {
  const inbox = useInbox();
  // The level the server confirmed for this page's last change: the session
  // record is read once, so without it a session that does not wait would show
  // its old level after a change.
  const [confirmed, setConfirmed] = createSignal<SessionPriority | null>(null);
  createEffect(() => {
    // A different focused session starts from its own record.
    void sessionId();
    setConfirmed(null);
  });
  // The inbox's copy is fresher than the session record (it is re-read on
  // every change); the record covers a session that does not wait.
  const priority = (): SessionPriority | undefined => {
    const id = sessionId();
    return confirmed() ?? (id ? inbox?.itemFor(id)?.priority : undefined) ?? recorded();
  };
  const change = async (level: SessionPriority): Promise<SessionPriority> => {
    const id = sessionId();
    if (!inbox || !id) throw new Error(format(t`The inbox is not available`));
    const confirmedLevel = await inbox.setPriority(id, level);
    setConfirmed(confirmedLevel);
    return confirmedLevel;
  };
  return { priority, change, available: () => Boolean(inbox) };
}

export function TaskPriorityLight(props: TaskPriorityLightProps) {
  const state =
    props.state ??
    createSessionPriority(
      () => props.sessionId,
      () => props.priority,
    );
  const priority = state.priority;
  const change = state.change;

  onMount(() => {
    const onKey = (event: KeyboardEvent) => {
      if (props.active === false) return;
      if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey) return;
      if (isTextEntry(event.target)) return;
      const index = ['1', '2', '3', '4'].indexOf(event.key);
      const level = SESSION_PRIORITIES[index];
      if (index < 0 || !level || level === (priority() ?? 'normal')) return;
      event.preventDefault();
      void change(level).catch(() => undefined);
    };
    window.addEventListener('keydown', onKey);
    onCleanup(() => window.removeEventListener('keydown', onKey));
  });

  return (
    <PriorityLight
      priority={priority()}
      onChange={change}
      disabled={!state.available()}
      compact={props.compact === true}
    />
  );
}
