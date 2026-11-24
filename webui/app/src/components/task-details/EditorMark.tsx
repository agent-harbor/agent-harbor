/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Open in IDE icon's glyph (operator, 2026-11-18: "The 'Open in IDE'
 * button is not very recognizable"). With a stored editor it is a simple
 * monochrome mark of that editor, drawn here (no fetch): VS Code's folded
 * ribbon, Cursor's cube, Windsurf's waves. Without one, or for an editor
 * without a mark, a code window with an arrow out of it. Every glyph draws in
 * `currentColor`, so it takes the crumb icons' colours and hover.
 */

import { Match, Switch, type JSX } from 'solid-js';

/** The editors that have a mark; any other id draws the generic glyph. */
export const EDITOR_MARKS = ['vscode', 'cursor', 'windsurf', 'zed', 'jetbrains'] as const;

export function EditorMark(props: { editor?: string | undefined; class?: string }): JSX.Element {
  const cls = () => props.class ?? 'h-3.5 w-3.5';
  return (
    <Switch
      fallback={
        // A code window with an arrow out of its corner: "open this in an editor".
        <svg
          class={cls()}
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          stroke-width="2"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
          data-editor-mark="generic"
        >
          <path d="M13 3H5a2 2 0 00-2 2v14a2 2 0 002 2h14a2 2 0 002-2v-8" />
          <path d="M8 11l-2 2 2 2M12 11l2 2-2 2" />
          <path d="M16 3h5v5M21 3l-8 8" />
        </svg>
      }
    >
      <Match when={props.editor === 'vscode'}>
        {/* The folded ribbon: a tall right bar and the two angled strokes into it. */}
        <svg
          class={cls()}
          viewBox="0 0 24 24"
          fill="currentColor"
          aria-hidden="true"
          data-editor-mark="vscode"
        >
          <path
            fill-rule="evenodd"
            d="M17.2 1.6 22 3.9v16.2l-4.8 2.3-9.6-8.8-4 3.1L2 15.9V8.1l1.6-.8 4 3.1 9.6-8.8zM17.3 7 11 12l6.3 5V7zM3.9 9.7v4.6L6.4 12 3.9 9.7z"
          />
        </svg>
      </Match>
      <Match when={props.editor === 'cursor'}>
        {/* The isometric cube with its lit facet. */}
        <svg class={cls()} viewBox="0 0 24 24" aria-hidden="true" data-editor-mark="cursor">
          <path
            d="M12 2 21 7v10l-9 5-9-5V7l9-5z"
            fill="none"
            stroke="currentColor"
            stroke-width="1.8"
            stroke-linejoin="round"
          />
          <path d="M3.5 7.3 12 12V21.5L20.5 7.3z" fill="currentColor" fill-opacity="0.85" />
        </svg>
      </Match>
      <Match when={props.editor === 'windsurf'}>
        {/* Three waves. */}
        <svg
          class={cls()}
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          stroke-width="2"
          stroke-linecap="round"
          aria-hidden="true"
          data-editor-mark="windsurf"
        >
          <path d="M2 7c2.5 0 2.5-2 5-2s2.5 2 5 2 2.5-2 5-2 2.5 2 5 2" />
          <path d="M2 12c2.5 0 2.5-2 5-2s2.5 2 5 2 2.5-2 5-2 2.5 2 5 2" />
          <path d="M2 17c2.5 0 2.5-2 5-2s2.5 2 5 2 2.5-2 5-2 2.5 2 5 2" />
        </svg>
      </Match>
      <Match when={props.editor === 'zed'}>
        {/* A boxed Z. */}
        <svg
          class={cls()}
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          stroke-width="2"
          stroke-linejoin="round"
          aria-hidden="true"
          data-editor-mark="zed"
        >
          <rect x="3" y="3" width="18" height="18" rx="2" />
          <path d="M8 8h8l-8 8h8" stroke-linecap="round" />
        </svg>
      </Match>
      <Match when={props.editor === 'jetbrains'}>
        {/* The square with its underscore. */}
        <svg
          class={cls()}
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          stroke-width="2"
          aria-hidden="true"
          data-editor-mark="jetbrains"
        >
          <rect x="3" y="3" width="18" height="18" />
          <path d="M7 17h6" stroke-linecap="round" />
        </svg>
      </Match>
    </Switch>
  );
}
