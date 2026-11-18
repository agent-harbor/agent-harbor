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

import { For, createEffect, createSignal, onCleanup, onMount, type Accessor } from 'solid-js';

import { SESSION_PRIORITIES, type SessionPriority } from '@agent-harbor/rest-client';
import { isTextEntry, useInbox } from '../../contexts/InboxContext';
import { PriorityLight } from './PriorityLight';

export interface TaskPriorityLightProps {
  sessionId: string;
  /** The session's level as the session record has it. */
  priority: SessionPriority | undefined;
  /** Whether the page is on screen; a warm page binds no keys (TDP-AREQ1). */
  active?: boolean;
  /**
   * The level and its setter, when the page shows the level in more than one
   * place (the light and the status bar's select) and they must agree.
   */
  state?: SessionPriorityState;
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
    if (!inbox || !id) throw new Error('The inbox is not available');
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

  return <PriorityLight priority={priority()} onChange={change} disabled={!state.available()} />;
}

const levelName = (level: SessionPriority) => level[0]!.toUpperCase() + level.slice(1);

/**
 * The priority as a compact select (restored from the inbox strip of
 * `4ccd5fb2d^`), for the page's status bar. It changes the same state as the
 * light; the keys 1 to 4 stay with the light.
 */
export function TaskPrioritySelect(props: { state: SessionPriorityState }) {
  const [saving, setSaving] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const set = async (level: SessionPriority) => {
    if (level === (props.state.priority() ?? 'normal') || saving()) return;
    setSaving(true);
    setError(null);
    try {
      await props.state.change(level);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setSaving(false);
    }
  };
  return (
    <label class="inline-flex flex-none items-center gap-1 text-[11px] text-muted">
      <span>Priority</span>
      <select
        class="h-5 rounded border border-bdr bg-surface-page px-1 text-[11px] text-primary focus:border-brand/50 focus:outline-none disabled:opacity-60"
        value={props.state.priority() ?? 'normal'}
        disabled={saving() || !props.state.available()}
        onChange={event => void set(event.currentTarget.value as SessionPriority)}
        data-testid="priority-control"
        title={
          error() ? `Could not change the priority: ${error()}` : 'Keys 1 to 4 set urgent to low'
        }
      >
        <For each={SESSION_PRIORITIES}>
          {(level, index) => (
            <option value={level}>
              {index() + 1} · {levelName(level)}
            </option>
          )}
        </For>
      </select>
    </label>
  );
}
