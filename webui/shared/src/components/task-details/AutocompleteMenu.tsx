/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The composer's completion menu and ghost text (specs/WebUI-PRD.md
 * WAC-AREQ3/4; specs/Design-System/WebUI/instruction-card.md CARD-56..CARD-59):
 * the one view of `AutocompleteVM`, drawn by `InstructionsCard` on every
 * page. A listbox that opens upward over the field, its header naming the
 * source and the keys, one row per candidate (an icon and word for its kind,
 * the label with the typed characters in bold, a muted detail), and the
 * loading, no-match and unavailable states in words.
 */

import { For, Match, Show, Switch, createEffect, type JSX } from 'solid-js';

import {
  completionOptionId,
  type AutocompleteState,
  type CompletionItem,
  type CompletionKind,
  type ComposerMode,
} from '../../viewmodel/autocomplete-vm.js';
import { format, t } from '../../l10n';

/** The word naming a candidate's kind, in the current locale. */
function kindWord(kind: CompletionKind): string {
  switch (kind) {
    case 'workspace-file':
    case 'file':
      return format(t({ ctx: 'completion kind' })`file`);
    case 'directory':
      return format(t({ ctx: 'completion kind' })`folder`);
    case 'workflow':
      return format(t({ ctx: 'completion kind' })`workflow`);
    case 'agent-command':
      return format(t({ ctx: 'completion kind' })`agent`);
    case 'command':
      return format(t({ ctx: 'completion kind' })`shell`);
    case 'term':
      return format(t({ ctx: 'completion kind' })`term`);
  }
}

/** A 14 px stroke icon per kind, in the composer's icon set. */
function KindIcon(props: { kind: CompletionKind }): JSX.Element {
  const path = () => {
    switch (props.kind) {
      case 'directory':
        return 'M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z';
      case 'workflow':
        return 'M5 4h4v4H5zM15 16h4v4h-4zM7 8v4a2 2 0 0 0 2 2h8v2';
      case 'agent-command':
        return 'M4 17l6-6-6-6M12 19h8';
      case 'command':
        return 'M4 6h16v12H4zM7 10l3 2-3 2M12 14h4';
      case 'term':
        return 'M5 7h14M5 12h10M5 17h6';
      default:
        return 'M7 3h7l5 5v13H7zM14 3v5h5';
    }
  };
  return (
    <svg
      class="h-3.5 w-3.5 flex-none"
      fill="none"
      stroke="currentColor"
      stroke-width="2"
      stroke-linecap="round"
      stroke-linejoin="round"
      viewBox="0 0 24 24"
      aria-hidden="true"
    >
      <path d={path()} />
    </svg>
  );
}

/** The label with the needle's characters in bold, matched in order, case-insensitively. */
function Highlighted(props: { label: string; needle: string }): JSX.Element {
  const parts = () => {
    const out: { text: string; hit: boolean }[] = [];
    const needle = props.needle.toLowerCase();
    // A contiguous match (the basename's first) reads best; else in order.
    const lower = props.label.toLowerCase();
    const base = lower.lastIndexOf('/', lower.length - 2) + 1;
    const at = needle
      ? lower.indexOf(needle, base) >= 0
        ? lower.indexOf(needle, base)
        : lower.indexOf(needle)
      : -1;
    if (at >= 0) {
      return [
        { text: props.label.slice(0, at), hit: false },
        { text: props.label.slice(at, at + needle.length), hit: true },
        { text: props.label.slice(at + needle.length), hit: false },
      ].filter(p => p.text);
    }
    let n = 0;
    for (const ch of props.label) {
      const hit = n < needle.length && ch.toLowerCase() === needle[n];
      if (hit) n++;
      const last = out[out.length - 1];
      if (last && last.hit === hit) last.text += ch;
      else out.push({ text: ch, hit });
    }
    return out;
  };
  return (
    <For each={parts()}>
      {part => (part.hit ? <b class="font-semibold text-heading">{part.text}</b> : part.text)}
    </For>
  );
}

export interface AutocompleteMenuProps {
  state: AutocompleteState;
  mode: ComposerMode;
  /** The DOM id the field's `aria-controls` names. */
  id: string;
  onSelect: (index: number) => void;
  onAccept: (index: number) => void;
}

export function AutocompleteMenu(props: AutocompleteMenuProps): JSX.Element {
  let list: HTMLUListElement | undefined;
  const title = () => props.state.token?.trigger.title ?? '';
  const needle = () => props.state.token?.needle ?? '';
  const emptyText = () => {
    const typed = needle();
    return typed
      ? format(
          t({
            comment: 'typed: the text typed after the completion trigger',
          })`Nothing matches “${typed}”.`,
        )
      : format(t`Nothing to offer here.`);
  };

  // Keep the highlighted row in view as the arrows move it.
  createEffect(() => {
    const index = props.state.selected;
    if (index < 0 || !list) return;
    const row = list.querySelector<HTMLElement>(`[data-index="${index}"]`);
    row?.scrollIntoView?.({ block: 'nearest' });
  });

  return (
    <div
      class="@container absolute bottom-full start-0 z-40 mb-1 w-full max-w-[min(560px,100%)] overflow-hidden rounded-lg border border-bdr-interactive bg-surface-overlay text-xs shadow-lg"
      data-testid="autocomplete-menu"
      data-status={props.state.status}
      data-trigger={props.state.token?.trigger.kind}
      data-mode={props.mode}
      // The field keeps the focus (and its caret) while the pointer is used.
      onMouseDown={event => event.preventDefault()}
    >
      <div class="flex items-center gap-2 overflow-hidden whitespace-nowrap border-b border-bdr-subtle px-2.5 py-1 text-[11px] text-secondary">
        <span class="flex-none font-medium text-heading" data-testid="autocomplete-title">
          {title()}
        </span>
        <span class="min-w-0 truncate text-muted" data-testid="autocomplete-scope">
          {props.mode === 'session'
            ? format(t({ ctx: 'completion scope' })`in this session`)
            : format(t({ ctx: 'completion scope' })`for the new task`)}
        </span>
        <span
          class="ms-auto hidden flex-none gap-2 text-muted @min-[520px]:flex"
          aria-hidden="true"
        >
          <span>
            <kbd class="kbd">↑↓</kbd> {format(t({ ctx: 'completion key hint' })`choose`)}
          </span>
          <span>
            <kbd class="kbd">{format(t({ ctx: 'keyboard key' })`Tab`)}</kbd>{' '}
            {format(t({ ctx: 'completion key hint' })`complete`)}
          </span>
          <span>
            <kbd class="kbd">{format(t({ ctx: 'keyboard key' })`Enter`)}</kbd>{' '}
            {format(t({ ctx: 'completion key hint' })`insert`)}
          </span>
          <span>
            <kbd class="kbd">{format(t({ ctx: 'keyboard key' })`Esc`)}</kbd>{' '}
            {format(t({ ctx: 'completion key hint' })`close`)}
          </span>
        </span>
      </div>
      <Switch>
        <Match when={props.state.status === 'loading'}>
          <p class="flex items-center gap-2 px-2.5 py-2 text-secondary" role="status">
            <span
              class="h-3 w-3 flex-none animate-spin rounded-full border-2 border-brand border-t-transparent motion-reduce:animate-none"
              aria-hidden="true"
            />
            {format(t`Searching…`)}
          </p>
        </Match>
        <Match when={props.state.status === 'empty'}>
          <p class="px-2.5 py-2 text-secondary" role="status" data-testid="autocomplete-empty">
            {emptyText()}
          </p>
        </Match>
        <Match when={props.state.status === 'unavailable'}>
          <p
            class="flex items-start gap-1.5 px-2.5 py-2 text-secondary"
            role="status"
            data-testid="autocomplete-unavailable"
          >
            <svg
              class="mt-0.5 h-3.5 w-3.5 flex-none text-status-warning"
              fill="none"
              stroke="currentColor"
              stroke-width="2"
              stroke-linecap="round"
              viewBox="0 0 24 24"
              aria-hidden="true"
            >
              <circle cx="12" cy="12" r="9" />
              <path d="M12 8v4m0 4h.01" />
            </svg>
            <span>
              <span class="text-primary">{format(t`Completion is unavailable.`)}</span>{' '}
              {props.state.reason}
            </span>
          </p>
        </Match>
        <Match when={props.state.status === 'ready'}>
          <ul
            ref={list}
            id={props.id}
            role="listbox"
            aria-label={title()}
            class="max-h-64 overflow-y-auto py-1"
            data-testid="autocomplete-list"
          >
            <For each={props.state.items}>
              {(item: CompletionItem, index) => (
                <li
                  id={completionOptionId(props.id, index())}
                  role="option"
                  aria-selected={props.state.selected === index()}
                  data-index={index()}
                  data-kind={item.kind}
                  data-testid="autocomplete-option"
                  class={`flex min-w-0 cursor-pointer items-center gap-2 px-2.5 py-1 ${
                    props.state.selected === index()
                      ? 'bg-brand/15 text-heading'
                      : 'text-primary hover:bg-surface-hover'
                  }`}
                  onMouseMove={() => {
                    if (props.state.selected !== index()) props.onSelect(index());
                  }}
                  onClick={() => props.onAccept(index())}
                >
                  <span class="text-secondary">
                    <KindIcon kind={item.kind} />
                  </span>
                  <span class="min-w-0 flex-1 truncate font-mono text-[12px]" dir="ltr">
                    <Highlighted label={item.label} needle={needle()} />
                  </span>
                  <Show when={item.detail}>
                    <span class="min-w-0 max-w-[45%] flex-none truncate text-secondary">
                      {item.detail}
                    </span>
                  </Show>
                  <span class="flex-none text-[11px] text-muted">{kindWord(item.kind)}</span>
                </li>
              )}
            </For>
          </ul>
        </Match>
      </Switch>
    </div>
  );
}

/**
 * The ghost text: a mirror of the field laid over it, the typed text
 * invisible and the continuation after the caret dimmed in two steps (the
 * shared part lighter, the shortest completion's rest brighter; Task-Entry-TUI-PRD
 * §6.1.2). It takes the field's font and wrapping from the classes it is
 * given, and scrolls with it.
 */
export function GhostText(props: {
  text: string;
  caret: number;
  shared: string;
  shortest: string;
  class: string;
  scrollTop: number;
}): JSX.Element {
  return (
    <div
      class={`pointer-events-none absolute inset-0 overflow-hidden whitespace-pre-wrap break-words ${props.class}`}
      aria-hidden="true"
      data-testid="autocomplete-ghost"
    >
      {/* `dir="auto"` as the field's: the same text, so the same direction. */}
      <div dir="auto" style={{ transform: `translateY(${-props.scrollTop}px)` }}>
        <span class="invisible">{props.text.slice(0, props.caret)}</span>
        <span class="text-muted opacity-60" data-testid="autocomplete-ghost-shared">
          {props.shared}
        </span>
        <span class="text-secondary opacity-80" data-testid="autocomplete-ghost-shortest">
          {props.shortest}
        </span>
        <span class="invisible">{props.text.slice(props.caret)}</span>
      </div>
    </div>
  );
}
