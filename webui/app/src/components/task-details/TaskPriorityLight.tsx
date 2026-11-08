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

import { createEffect, createSignal, onCleanup, onMount } from 'solid-js';

import { SESSION_PRIORITIES, type SessionPriority } from '@agent-harbor/rest-client';
import { isTextEntry, useInbox } from '../../contexts/InboxContext';
import { PriorityLight } from './PriorityLight';

export interface TaskPriorityLightProps {
  sessionId: string;
  /** The session's level as the session record has it. */
  priority: SessionPriority | undefined;
  /** Whether the page is on screen; a warm page binds no keys (TDP-AREQ1). */
  active?: boolean;
}

export function TaskPriorityLight(props: TaskPriorityLightProps) {
  const inbox = useInbox();
  // The level the server confirmed for this page's last change: the session
  // record is read once, so without it a session that does not wait would show
  // its old level after a change.
  const [confirmed, setConfirmed] = createSignal<SessionPriority | null>(null);
  createEffect(() => {
    // A different focused session starts from its own record.
    void props.sessionId;
    setConfirmed(null);
  });
  // The inbox's copy is fresher than the session record (it is re-read on
  // every change); the record covers a session that does not wait.
  const priority = (): SessionPriority | undefined =>
    confirmed() ?? inbox?.itemFor(props.sessionId)?.priority ?? props.priority;

  const change = async (level: SessionPriority): Promise<SessionPriority> => {
    if (!inbox) throw new Error('The inbox is not available');
    const confirmedLevel = await inbox.setPriority(props.sessionId, level);
    setConfirmed(confirmedLevel);
    return confirmedLevel;
  };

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

  return <PriorityLight priority={priority()} onChange={change} disabled={!inbox} />;
}
