/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * The strip under a task-details page's header (specs/Inbox-Prioritization.md
 * § "Navigation: Prev and Next beside the Bell", § "WebUI Changes"): the
 * session's priority chip and control, its warmth chip with the countdown,
 * and, while the session waits in the inbox, the selector's explanation line
 * and, when the operator arrived through Prev / Next, its place ("2 of 5").
 *
 * Keys `1` to `4` set the priority (`urgent` to `low`) while no text field
 * has focus; digits typed into an answer field change nothing.
 */

import { For, Show, createEffect, createSignal, onCleanup, onMount } from 'solid-js';

import {
  SESSION_PRIORITIES,
  type SessionCacheWarmth,
  type SessionPriority,
} from '@agent-harbor/rest-client';
import { PriorityChip, WarmthChip } from '@agent-harbor/webui-shared/components/inbox/InboxChips';
import { liveExplanation } from '@agent-harbor/webui-shared/viewmodel/inbox-vm';
import { isTextEntry, useInbox } from '../../contexts/InboxContext';

export interface InboxItemStripProps {
  sessionId: string;
  /** The session's level as the session record has it. */
  priority: SessionPriority | undefined;
  /** The session's warmth estimate as the session record has it. */
  cacheWarmth: SessionCacheWarmth | undefined;
}

const label = (level: SessionPriority) => level[0]!.toUpperCase() + level.slice(1);

export function InboxItemStrip(props: InboxItemStripProps) {
  const inbox = useInbox();
  const [saving, setSaving] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const item = () => inbox?.itemFor(props.sessionId) ?? null;
  // The level the server confirmed for this page's last change: the page's
  // session record is read once, so without it a session that does not wait
  // would show its old level after a change.
  const [confirmed, setConfirmed] = createSignal<SessionPriority | null>(null);
  createEffect(() => {
    // This is the session the page focuses: the item on screen.
    inbox?.show(props.sessionId);
    setConfirmed(null);
  });
  // The inbox's copy is fresher than the session record (it is re-read on
  // every change); the record covers a session that does not wait.
  const priority = () => confirmed() ?? item()?.priority ?? props.priority ?? 'normal';
  const warmth = () => item()?.cacheWarmth ?? props.cacheWarmth;
  const serverNow = () => inbox?.serverNow() ?? Date.now();

  const setPriority = async (level: SessionPriority) => {
    if (!inbox || level === priority() || saving()) return;
    setSaving(true);
    setError(null);
    try {
      setConfirmed(await inbox.setPriority(props.sessionId, level));
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setSaving(false);
    }
  };

  onMount(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey) return;
      if (isTextEntry(event.target)) return;
      const index = ['1', '2', '3', '4'].indexOf(event.key);
      const level = SESSION_PRIORITIES[index];
      if (index < 0 || !level) return;
      event.preventDefault();
      void setPriority(level);
    };
    window.addEventListener('keydown', onKey);
    onCleanup(() => window.removeEventListener('keydown', onKey));
  });

  return (
    <div
      class="flex flex-wrap items-center gap-2 border-b border-bdr-subtle bg-surface-page/60 px-4 py-1.5 text-xs"
      data-testid="inbox-item-strip"
      data-session-id={props.sessionId}
    >
      <PriorityChip priority={priority()} />
      <WarmthChip warmth={warmth()} serverNowMs={serverNow()} />
      <Show when={item()}>
        {current => (
          <span class="min-w-0 truncate text-secondary" data-testid="inbox-explanation">
            {liveExplanation(current(), serverNow())}
          </span>
        )}
      </Show>
      <Show when={inbox?.arrivedByNavigation() && inbox.position()}>
        {place => (
          <span class="font-mono text-muted" data-testid="inbox-position">
            {place().index} of {place().total}
          </span>
        )}
      </Show>
      <label class="ml-auto flex items-center gap-1 text-muted">
        <span>Priority</span>
        <select
          class="rounded border border-bdr-subtle bg-surface-page px-1 py-0.5 text-primary"
          value={priority()}
          disabled={saving()}
          onChange={event => void setPriority(event.currentTarget.value as SessionPriority)}
          data-testid="priority-control"
          title="Keys 1 to 4 set urgent to low"
        >
          <For each={SESSION_PRIORITIES}>
            {(level, index) => (
              <option value={level}>
                {index() + 1} · {label(level)}
              </option>
            )}
          </For>
        </select>
      </label>
      <Show when={error()}>
        {message => (
          <span class="text-red-300" role="alert">
            Could not change the priority: {message()}
          </span>
        )}
      </Show>
    </div>
  );
}
