/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AgentActivityView -- Pure presentational component for agent activity.
 *
 * This component accepts pre-computed props (from AgentActivityVM) and renders
 * the activity UI without any context reads, SSE subscriptions, or side effects.
 * It is fully testable via Storybook with hardcoded props.
 */

import { For, Show } from 'solid-js';

import type { AgentActivityViewProps } from '../../viewmodel/agent-activity-vm';

/**
 * Pure presentational view for the agent activity panel.
 *
 * Renders the exact same HTML structure, CSS classes, and data-testid
 * attributes as the original AgentActivity component, but derives all
 * display values from the provided props rather than from mock data.
 */
export const AgentActivityView = (props: AgentActivityViewProps) => {
  return (
    <div class="flex h-3/5 flex-col p-4">
      <h3 class="mb-3 text-sm font-semibold text-gray-900">{props.title}</h3>
      <Show when={props.hasOverflow}>
        <div class="mb-2 text-xs text-gray-400">
          {props.overflowCount} earlier {props.overflowCount === 1 ? 'event' : 'events'} hidden
        </div>
      </Show>
      <div class="flex-1 space-y-2 overflow-y-auto">
        <For each={props.rows}>
          {row => (
            <div class="flex space-x-3">
              <span class="w-16 flex-shrink-0 text-xs text-gray-500">{row.timestamp}</span>
              <div class="min-w-0 flex-1">
                {row.type === 'thinking' && (
                  <div class="text-sm text-gray-700">
                    <span class="font-medium">{row.icon} </span>
                    {row.content}
                  </div>
                )}
                {row.type === 'tool' && (
                  <div class="text-sm text-gray-700">
                    <span class="font-medium">{row.icon} </span>
                    {row.content}
                    {row.lastLine && (
                      <div class="mt-1 pl-4 font-mono text-xs text-gray-600">{row.lastLine}</div>
                    )}
                  </div>
                )}
                {row.type === 'file_edit' && (
                  <div class="text-sm text-gray-700">
                    <span class="font-medium">{row.icon} </span>
                    {row.content}
                  </div>
                )}
              </div>
            </div>
          )}
        </For>
      </div>
    </div>
  );
};
