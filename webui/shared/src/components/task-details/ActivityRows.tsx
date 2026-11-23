/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The feed's own row forms (specs/Activity-Feed-Presentation.md): a
 * coalesced group's or a turn summary's header, a shortened output or thought
 * with its "… +N lines (show all)", a `· N hidden ·` marker, a technical
 * event's quiet row, and the row menu (`⋯` and right click). The patterns
 * follow AFP-AREQ5's study: a header per call with one `⎿` result line, the
 * state in the bullet's colour, the expand hint on the clamp itself.
 */

import { For, Show, createSignal, onCleanup, onMount, type JSX } from 'solid-js';

import { formatWorkDuration, type ActivityRow } from '../../lib/activity-presentation.js';

/** The bullet's colour by the row's state. */
function bulletClass(row: ActivityRow, reducedMotion: boolean): string {
  if (row.state === 'failed') return 'text-status-error';
  if (row.state === 'running') return `text-brand-primary ${reducedMotion ? '' : 'animate-pulse'}`;
  return 'text-status-success';
}

/** A group's (or a summary's) header: `● Read 4 files · auth.rs, session.rs, +2`. */
export function ActivityGroupHeader(props: {
  row: ActivityRow;
  expanded: boolean;
  reducedMotion: boolean;
  onToggle: () => void;
}): JSX.Element {
  const duration = () => props.row.endMs - props.row.startMs;
  return (
    <button
      type="button"
      class="flex w-full min-w-0 items-baseline gap-2 rounded-md px-3 py-1.5 text-left text-sm hover:bg-surface-overlay/60 focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400/50"
      aria-expanded={props.expanded}
      data-testid="activity-group-header"
      data-row-state={props.row.state}
      onClick={event => {
        event.stopPropagation();
        props.onToggle();
      }}
    >
      <span
        class={`flex-none text-xs ${bulletClass(props.row, props.reducedMotion)}`}
        aria-hidden="true"
      >
        ●
      </span>
      <span class="flex-none font-medium text-primary">{props.row.title}</span>
      <Show when={props.row.detail}>
        <span class="min-w-0 truncate text-muted">· {props.row.detail}</span>
      </Show>
      <span class="ml-auto flex flex-none items-baseline gap-2 text-xs text-muted">
        <Show when={props.row.failed > 0 && props.row.kind === 'group'}>
          <span class="text-status-error">{props.row.failed} failed</span>
        </Show>
        <Show when={props.row.kind === 'group' && duration() >= 1000}>
          <span>{formatWorkDuration(duration())}</span>
        </Show>
        <span aria-hidden="true">{props.expanded ? '▾' : '▸'}</span>
      </span>
    </button>
  );
}

/** The lines of a row's text the level shows, and how many it leaves out. */
export function clampText(text: string, lines: number): { shown: string; more: number } {
  const all = text.replace(/\n+$/, '').split('\n');
  if (all.length <= lines) return { shown: all.join('\n'), more: 0 };
  return { shown: all.slice(0, lines).join('\n'), more: all.length - lines };
}

/** Whether a row's text is longer than its level shows. */
export function isClamped(row: ActivityRow): boolean {
  if (row.clampLines === null || !row.text) return false;
  if (row.category === 'thought') return clampText(row.text, Math.max(1, row.clampLines)).more > 0;
  return clampText(row.text, row.clampLines).more > 0;
}

/**
 * A shortened row: the call's header and the first lines of its output under
 * `⎿`, or a thought's one-line stub, ending in `… +N lines (show all)`.
 */
export function ActivityCompactRow(props: {
  row: ActivityRow;
  reducedMotion: boolean;
  onShowAll: () => void;
}): JSX.Element {
  const isThought = () => props.row.category === 'thought';
  const clamp = () =>
    clampText(
      props.row.text ?? '',
      isThought() ? Math.max(1, props.row.clampLines ?? 1) : (props.row.clampLines ?? 0),
    );
  return (
    <div class="min-w-0 px-3 py-1.5 text-sm" data-testid="activity-compact-row">
      <div class="flex min-w-0 items-baseline gap-2">
        <span
          class={`flex-none text-xs ${isThought() ? 'text-muted' : bulletClass(props.row, props.reducedMotion)}`}
          aria-hidden="true"
        >
          {isThought() ? '✻' : '●'}
        </span>
        <span class="min-w-0 truncate font-medium text-primary" title={props.row.title}>
          {props.row.title}
        </span>
      </div>
      <Show when={isThought() || props.row.clampLines !== 0}>
        <div class="ml-5 flex min-w-0 gap-2 text-secondary">
          <span class="flex-none text-muted" aria-hidden="true">
            ⎿
          </span>
          <pre
            class="min-w-0 whitespace-pre-wrap break-words font-mono text-(length:--content-code-size) leading-(--content-code-line)"
            classList={{ 'text-status-error': props.row.state === 'failed' }}
          >
            {props.row.state === 'failed' ? props.row.detail : clamp().shown}
          </pre>
        </div>
      </Show>
      <Show when={clamp().more > 0}>
        <button
          type="button"
          class="ml-9 font-mono text-xs text-muted hover:text-brand-primary focus:outline-none focus-visible:underline"
          data-testid="activity-show-all"
          onClick={event => {
            event.stopPropagation();
            props.onShowAll();
          }}
        >
          … +{clamp().more} lines (show all)
        </button>
      </Show>
    </div>
  );
}

/**
 * A sub-agent (AFP-AREQ3b, AFP-AREQ5): `● Agent(<its task>)`, `⎿ Done (4 tool
 * uses · 2s)` (or Running…, or its error), and its report, shortened at the
 * level's clamp with "… +N lines (show all)". Its call, its prompt and the
 * completion the parent was told are this one row. Opened ("Prompt and
 * response", feed-styles.md FST-B-44), it shows the prompt the sub-agent was
 * started with and its whole response, each under its label.
 */
export function ActivitySubAgentRow(props: {
  row: ActivityRow;
  reducedMotion: boolean;
  showAll: boolean;
  onShowAll: () => void;
}): JSX.Element {
  const [opened, setOpened] = createSignal(false);
  const prompt = () => (props.row.prompt ?? '').replace(/\n+$/, '');
  const clamp = () =>
    opened() || props.showAll || props.row.clampLines === null
      ? { shown: (props.row.text ?? '').replace(/\n+$/, ''), more: 0 }
      : clampText(props.row.text ?? '', props.row.clampLines);
  return (
    <div class="min-w-0 px-3 py-1.5 text-sm" data-testid="activity-subagent-row">
      <div class="flex min-w-0 items-baseline gap-2">
        <span
          class={`flex-none text-xs ${bulletClass(props.row, props.reducedMotion)}`}
          aria-hidden="true"
        >
          ●
        </span>
        <span class="min-w-0 truncate font-medium text-primary" title={props.row.title}>
          {props.row.title}
        </span>
      </div>
      <Show when={props.row.detail}>
        <div class="ml-5 flex min-w-0 gap-2 text-xs text-secondary">
          <span class="flex-none text-muted" aria-hidden="true">
            ⎿
          </span>
          <span
            class="min-w-0 truncate"
            classList={{ 'text-status-error': props.row.state === 'failed' }}
            data-testid="activity-subagent-status"
          >
            {props.row.detail}
          </span>
        </div>
      </Show>
      <Show when={opened() && prompt()}>
        <div class="ml-9 mt-1 text-[11px] font-semibold uppercase tracking-wide text-muted">
          Prompt
        </div>
        <pre
          class="ml-9 min-w-0 whitespace-pre-wrap break-words font-sans text-sm text-secondary"
          data-testid="activity-subagent-prompt"
        >
          {prompt()}
        </pre>
        <Show when={clamp().shown}>
          <div class="ml-9 mt-1 text-[11px] font-semibold uppercase tracking-wide text-muted">
            Response
          </div>
        </Show>
      </Show>
      <Show when={clamp().shown}>
        <pre
          class="ml-9 min-w-0 whitespace-pre-wrap break-words font-sans text-sm text-primary"
          data-testid="activity-subagent-report"
        >
          {clamp().shown}
        </pre>
      </Show>
      <Show when={clamp().more > 0}>
        <button
          type="button"
          class="ml-9 font-mono text-xs text-muted hover:text-brand-primary focus:outline-none focus-visible:underline"
          data-testid="activity-show-all"
          onClick={event => {
            event.stopPropagation();
            props.onShowAll();
          }}
        >
          … +{clamp().more} lines (show all)
        </button>
      </Show>
      <Show when={prompt()}>
        <button
          type="button"
          class="ml-9 font-mono text-xs text-muted hover:text-brand-primary focus:outline-none focus-visible:underline"
          data-testid="activity-subagent-open"
          aria-expanded={opened()}
          onClick={event => {
            event.stopPropagation();
            setOpened(value => !value);
          }}
        >
          {opened() ? 'Hide the prompt' : 'Prompt and response'}
        </button>
      </Show>
    </div>
  );
}

/** `· N hidden ·`: a run of technical events left out (AFP-AREQ2); a click reveals them. */
export function ActivityHiddenMarker(props: {
  row: ActivityRow;
  expanded: boolean;
  onToggle: () => void;
}): JSX.Element {
  const count = () => props.row.members.reduce((n, member) => n + member.events.length, 0);
  return (
    <div class="flex justify-center py-0.5">
      <button
        type="button"
        class="rounded px-2 text-[11px] text-muted/80 hover:text-secondary focus:outline-none focus-visible:ring-1 focus-visible:ring-cyan-400/50"
        aria-expanded={props.expanded}
        data-testid="activity-hidden-marker"
        title={props.expanded ? 'Hide these technical events' : 'Show these technical events'}
        onClick={event => {
          event.stopPropagation();
          props.onToggle();
        }}
      >
        · {count()} hidden ·
      </button>
    </div>
  );
}

/** A technical event as a quiet row (verbosity 3, or revealed). */
export function ActivityTechnicalRow(props: { row: ActivityRow }): JSX.Element {
  return (
    <div
      class="flex min-w-0 items-baseline gap-2 px-3 py-0.5 font-mono text-[11px] text-muted"
      data-testid="activity-technical-row"
    >
      <span aria-hidden="true">·</span>
      <span class="min-w-0 truncate" title={props.row.title}>
        {props.row.title}
      </span>
    </div>
  );
}

/** A plain row for a fact with no card of its own (a lone diff, say). */
export function ActivityPlainRow(props: { row: ActivityRow; reducedMotion: boolean }): JSX.Element {
  return (
    <div class="min-w-0 px-3 py-1.5 text-sm" data-testid="activity-plain-row">
      <div class="flex min-w-0 items-baseline gap-2">
        <span
          class={`flex-none text-xs ${bulletClass(props.row, props.reducedMotion)}`}
          aria-hidden="true"
        >
          ●
        </span>
        <span class="min-w-0 truncate font-medium text-primary">{props.row.title}</span>
      </div>
      <Show when={props.row.detail}>
        <div class="ml-5 flex gap-2 text-xs text-secondary">
          <span class="text-muted" aria-hidden="true">
            ⎿
          </span>
          <span class="min-w-0 truncate">{props.row.detail}</span>
        </div>
      </Show>
    </div>
  );
}

export interface ActivityRowMenuItem {
  id: string;
  label: string;
  run: () => void;
}

/** The row menu, at the pointer (right click) or under the row's `⋯`. */
export function ActivityRowMenu(props: {
  x: number;
  y: number;
  items: ActivityRowMenuItem[];
  onClose: () => void;
}): JSX.Element {
  let menu: HTMLDivElement | undefined;
  const [, setReady] = createSignal(false);
  onMount(() => {
    menu?.querySelector<HTMLElement>('[role="menuitem"]')?.focus();
    setReady(true);
    const away = (event: Event) => {
      if (menu && !menu.contains(event.target as Node)) props.onClose();
    };
    const key = (event: KeyboardEvent) => {
      if (event.key === 'Escape') props.onClose();
    };
    document.addEventListener('pointerdown', away, true);
    document.addEventListener('keydown', key, true);
    onCleanup(() => {
      document.removeEventListener('pointerdown', away, true);
      document.removeEventListener('keydown', key, true);
    });
  });
  return (
    <div
      ref={menu}
      role="menu"
      class="popup-surface fixed z-50 min-w-[14rem] rounded-md border border-bdr-subtle py-1 text-sm shadow-lg"
      style={{ left: `${props.x}px`, top: `${props.y}px` }}
      data-testid="activity-row-menu"
      onClick={event => event.stopPropagation()}
    >
      <For each={props.items}>
        {item => (
          <button
            type="button"
            role="menuitem"
            class="block w-full px-3 py-1.5 text-left text-primary hover:bg-surface-overlay focus:bg-surface-overlay focus:outline-none"
            data-testid={`activity-row-menu-${item.id}`}
            onClick={() => {
              item.run();
              props.onClose();
            }}
          >
            {item.label}
          </button>
        )}
      </For>
    </div>
  );
}
