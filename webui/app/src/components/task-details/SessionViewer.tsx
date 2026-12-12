/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A session's viewer: its GUI feed, its terminal (TUI) and its LLM traffic,
 * one shown and the others hidden (specs/WebUI-Task-Details-Page.md
 * TDP-AREQ11: switching is a visibility swap, never a remount). The task
 * page's centre column draws the focused session with it, and a Manager's
 * reframed question draws the asking session with it inside its form
 * (TDP-AREQ26, `size="embedded"`): one viewer component, no second wrapper.
 *
 * The views themselves (the `ActivityFeed`, the session's one `TerminalPanel`,
 * the `LlmTrafficPanel`) are the caller's: the viewer owns only which one
 * shows. The terminal and the LLM view mount the first time they are shown
 * (`terminalOpened`, `llmOpened`) and then stay, hidden, like the feed.
 */

import { Show, Suspense, createEffect, type JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import type { SessionViewKind } from '../../viewmodel/reframed-question-vm';

/**
 * A `ref` that keeps `inert` on the element while `hidden()` is true. Views that
 * stay mounted while another is shown (TDP-AREQ4, TDP-AREQ11) are removed from
 * the layout by their `hidden` class and from the tab order and the
 * accessibility tree by `inert`. Set as an attribute, which every browser
 * reflects to the `inert` property, so it also holds where the property is
 * missing.
 */
export function hiddenWhen(hidden: () => boolean): (element: HTMLElement) => void {
  return element => createEffect(() => element.toggleAttribute('inert', hidden()));
}

/** Each view's host: the feed and the LLM view are columns, the terminal scrolls. */
const HOST_CLASS: Record<SessionViewKind, string> = {
  activity: 'flex min-h-0 flex-1 flex-col',
  'raw-llm': 'flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden',
  terminal: 'relative min-h-0 min-w-0 flex-1 overflow-auto',
};

/** Each view host's test id (the centre column's, from before the viewer was one component). */
const COLUMN_TEST_ID: Record<SessionViewKind, string> = {
  activity: 'center-view-activity-host',
  'raw-llm': 'center-view-raw-llm',
  terminal: 'center-view-terminal',
};

export interface SessionViewerProps {
  /** The view shown. */
  view: SessionViewKind;
  /**
   * `column`: in the centre column, as tall as the column. `embedded`: moved
   * into a question's form, as tall as its box (the box sets the height).
   */
  size?: 'column' | 'embedded';
  /** The GUI feed. */
  activity: JSX.Element;
  /** Whether the terminal has been shown once (it then stays mounted). */
  terminalOpened?: boolean;
  terminal?: JSX.Element;
  /** Whether the LLM view has been shown once (it then stays mounted). */
  llmOpened?: boolean;
  llm?: JSX.Element;
  /** The hosts' test ids' prefix (`<prefix>-<view>`); none: the centre column's. */
  testIdPrefix?: string;
  /** Each host element as it mounts (the page keeps the terminal's, to focus and size it). */
  hostRef?: (kind: SessionViewKind, element: HTMLDivElement) => void;
}

export function SessionViewer(props: SessionViewerProps): JSX.Element {
  const host = (kind: SessionViewKind, children: () => JSX.Element) => (
    <div
      class={HOST_CLASS[kind]}
      classList={{ hidden: props.view !== kind }}
      ref={element => {
        hiddenWhen(() => props.view !== kind)(element);
        props.hostRef?.(kind, element);
      }}
      aria-hidden={props.view !== kind ? 'true' : undefined}
      data-testid={props.testIdPrefix ? `${props.testIdPrefix}-${kind}` : COLUMN_TEST_ID[kind]}
      data-session-view={kind}
      data-size={props.size ?? 'column'}
    >
      {children()}
    </div>
  );
  return (
    <>
      {host('activity', () => props.activity)}
      {/* LLM (TDP-AREQ24): read the first time it is shown and then kept,
          hidden. Its reads suspend here, in its own host, never the page
          around the viewer (a question's embedded view mounts it too). */}
      <Show when={props.llmOpened}>
        {host('raw-llm', () => (
          <Suspense
            fallback={
              <p class="m-0 px-3 py-2 text-xs text-secondary" role="status">
                {format(t`Loading the LLM traffic…`)}
              </p>
            }
          >
            {props.llm}
          </Suspense>
        ))}
      </Show>
      <Show when={props.terminalOpened}>{host('terminal', () => props.terminal)}</Show>
    </>
  );
}
