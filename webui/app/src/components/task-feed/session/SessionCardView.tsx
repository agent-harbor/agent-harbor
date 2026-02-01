/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SessionCardView — Pure presentational component for a session card.
 *
 * This component accepts pre-computed props (from SessionCardVM) and renders
 * the card UI without any context reads, SSE subscriptions, or side effects.
 * It is fully testable via Storybook with hardcoded props.
 */

import { For, Show } from 'solid-js';
import { A } from '@solidjs/router';

import type { SessionCardViewProps } from '../../../viewmodel/session-card-vm';
import { getStatusDisplay } from './SessionStatusDisplay';

/**
 * Pure presentational view for a session card.
 *
 * Renders the exact same HTML structure, CSS classes, and data-testid
 * attributes as the original SessionCard component, but derives all
 * display values from the provided props rather than from contexts or hooks.
 *
 * The View maps `sessionStatus` (enum) to visual properties (icon, color)
 * using the View-layer helper getStatusDisplay().
 */
export const SessionCardView = (props: SessionCardViewProps) => {
  // Map status enum to display properties (View-layer responsibility)
  const statusDisplay = () => getStatusDisplay(props.sessionStatus);

  return (
    <article
      data-testid="task-card"
      id={`task-${props.sessionId}`}
      data-task-id={props.sessionId}
      aria-labelledby={`session-heading-${props.sessionId}`}
      aria-selected={props.isSelected}
      class="rounded-lg border bg-white p-4 shadow-sm transition-all"
      classList={{
        'ring-2 ring-blue-500 border-blue-500 bg-blue-50 selected': props.isSelected,
        'border-gray-200': !props.isSelected,
      }}
      tabindex={props.isSelected ? '0' : '-1'}
      onClick={props.onSelect}
    >
      <div class="mb-2 flex items-center justify-between">
        <div class="flex min-w-0 flex-1 items-center space-x-2">
          <span
            class={`
              text-sm
              ${statusDisplay().color}
            `}
            aria-label={`Status: ${props.sessionStatus}`}
          >
            <span aria-hidden="true">{statusDisplay().icon}</span>
          </span>
          <h3
            id={`session-heading-${props.sessionId}`}
            class={`
              min-w-0 flex-1
              text-sm font-semibold
            `}
          >
            <A
              href={props.detailHref}
              data-testid="task-title-link"
              class={`
                cursor-pointer truncate text-gray-900
                hover:text-blue-600 hover:underline
                focus-visible:ring-2 focus-visible:ring-blue-500
                focus-visible:ring-offset-2
              `}
              title={props.prompt}
              onClick={e => {
                e.stopPropagation();
              }}
            >
              {props.truncatedPrompt}
            </A>
          </h3>
        </div>

        <div class="flex space-x-1">
          <Show when={props.canStop}>
            <button
              onClick={e => {
                e.stopPropagation();
                props.onStop();
              }}
              class={`
                rounded p-1 text-xs text-gray-400
                hover:bg-red-50 hover:text-red-600
                focus-visible:ring-2 focus-visible:ring-blue-500
                focus-visible:ring-offset-2
              `}
              title="Stop"
              aria-label="Stop session"
            >
              ⏹
            </button>
          </Show>
          <Show when={props.canCancel}>
            <button
              onClick={e => {
                e.stopPropagation();
                props.onCancel();
              }}
              class={`
                rounded p-1 text-xs text-gray-400
                hover:bg-red-50 hover:text-red-600
                focus-visible:ring-2 focus-visible:ring-blue-500
                focus-visible:ring-offset-2
              `}
              title="Cancel"
              aria-label="Cancel session"
            >
              ✕
            </button>
          </Show>
        </div>
      </div>

      <div class="mb-2 flex items-center space-x-1.5 text-xs text-gray-600">
        <span aria-hidden="true">📁</span>
        <span class="max-w-[120px] truncate">{props.repoName}</span>
        <Show when={props.branch}>
          <>
            <span class="text-gray-400">•</span>
            <span
              class={`
                max-w-[100px] truncate rounded bg-gray-100 px-1 py-0.5
                text-gray-700
              `}
            >
              {props.branch}
            </span>
          </>
        </Show>
        <span class="text-gray-400">•</span>
        <span aria-hidden="true">🤖</span>
        <span class="truncate">
          {props.agentType} v{props.agentVersion}
        </span>
        <span class="text-gray-400">•</span>
        <span aria-hidden="true">🕒</span>
        <time datetime={props.createdAtIso} class="truncate">
          {props.createdAtFormatted}
        </time>
      </div>

      <Show when={props.showActivity}>
        <div class="space-y-0.5">
          <For each={props.activityLines}>
            {(activity, index) => (
              <div
                class="h-4 truncate overflow-hidden text-xs"
                classList={{
                  'text-blue-600': Boolean(activity && index() === 2),
                  'text-gray-600': Boolean(activity && index() !== 2),
                  'text-transparent': Boolean(!activity),
                }}
                title={activity || ''}
              >
                {activity || '\u00A0'}
              </div>
            )}
          </For>
        </div>
      </Show>
    </article>
  );
};
