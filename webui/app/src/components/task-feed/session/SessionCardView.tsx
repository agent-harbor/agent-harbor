/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SessionCardView — Pure presentational component for a session card.
 *
 * Design matches the TaskManager demo from agent-harbor.com:
 * - Floating label title (positioned on border like a fieldset legend)
 * - Monospace font with small text
 * - Pulsing status indicator
 * - Badge-style metadata with proper icons
 * - Styled action buttons
 * - Activity lines with icons
 */

import { For, Show } from 'solid-js';
import { A } from '@solidjs/router';

import type { SessionCardViewProps } from '../../../viewmodel/session-card-vm';
import { getStatusDisplay } from './SessionStatusDisplay';
import { Icon } from '../../common/Icon';
import { MilestoneProgressBar } from '../../task-details/MilestoneProgress';
import { FeedbackBadge } from '../../task-details/FeedbackBadge';

/**
 * Pure presentational view for a session card.
 * Matches the visual style of the TaskManager demo on agent-harbor.com.
 */
export const SessionCardView = (props: SessionCardViewProps) => {
  const statusDisplay = () => getStatusDisplay(props.sessionStatus);

  // Determine if the task is actively running (for pulsing indicator)
  const isRunning = () =>
    props.sessionStatus === 'running' || props.sessionStatus === 'provisioning';

  // Determine if the task is paused and waiting for user input
  const isPaused = () => props.sessionStatus === 'paused';

  return (
    <article
      data-testid="task-card"
      id={`task-${props.sessionId}`}
      data-task-id={props.sessionId}
      aria-labelledby={`session-heading-${props.sessionId}`}
      aria-selected={props.isSelected}
      class={`
        relative rounded-xl border bg-[#0d1117]
        ${props.showActivity ? 'p-4 pt-5' : 'p-3 pt-4'}
        font-mono text-[11px] leading-relaxed
        shadow-lg transition-all duration-200
        hover:border-gray-700 hover:shadow-[0_0_15px_rgba(0,255,247,0.06)]
      `}
      classList={{
        'ring-2 ring-cyan-400/50 border-cyan-400/50 bg-cyan-500/5 shadow-[0_0_20px_rgba(0,255,247,0.15)]':
          props.isSelected,
        'border-brand/40 shadow-[0_0_15px_rgba(0,255,247,0.1)]': !props.isSelected && isPaused(),
        'border-gray-800/60': !props.isSelected && !isPaused(),
      }}
      tabindex={props.isSelected ? '0' : '-1'}
      onClick={props.onSelect}
    >
      {/* Floating label title - positioned on border like fieldset legend */}
      <div
        class={`
          absolute -top-2 left-3
          bg-[#0d1117] px-1.5
          text-[11px] font-bold
          border-x border-gray-950
          transition-colors
        `}
        classList={{
          'bg-cyan-500/5': props.isSelected,
        }}
      >
        <h3 id={`session-heading-${props.sessionId}`}>
          <A
            href={props.detailHref}
            data-testid="task-title-link"
            class={`
              cursor-pointer text-gray-200
              hover:text-brand hover:underline
              focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400
            `}
            title={props.prompt}
            onClick={e => e.stopPropagation()}
          >
            {props.truncatedPrompt}
          </A>
        </h3>
      </div>

      {/* Metadata row with status indicator */}
      <div class="flex items-start justify-between mb-3">
        <div class="flex flex-wrap items-center gap-1.5 text-[10px] text-gray-500">
          {/* Pulsing status indicator */}
          <Show when={isRunning()}>
            <span
              class={`
                w-1.5 h-1.5 rounded-full bg-orange-500
                animate-pulse
              `}
              aria-label={`Status: ${props.sessionStatus}`}
            />
          </Show>
          <Show when={!isRunning()}>
            <span
              class={`text-[10px] ${statusDisplay().color}`}
              aria-label={`Status: ${props.sessionStatus}`}
            >
              {statusDisplay().icon}
            </span>
          </Show>

          {/* Repo badge */}
          <span class="text-gray-400">{props.repoName}</span>
          <span class="text-gray-600">•</span>

          {/* Branch badge */}
          <Show when={props.branch}>
            <span class="text-gray-400">{props.branch}</span>
            <span class="text-gray-600">•</span>
          </Show>

          {/* Agent info */}
          <span class="text-gray-400">{props.agentType} (x1)</span>
          <span class="text-gray-600">•</span>

          {/* Timestamp */}
          <time datetime={props.createdAtIso} class="text-gray-500">
            {props.createdAtFormatted}
          </time>

          {/* Delivery indicator for completed sessions */}
          <Show when={props.sessionStatus === 'completed'}>
            <span class="text-gray-600">•</span>
            <span class="text-green-400 text-[10px]">✓ merged</span>
          </Show>

          {/* Change summary for completed/terminal sessions */}
          <Show when={props.changeSummary && !isRunning()}>
            <span class="text-gray-600">&bull;</span>
            <span class="text-gray-300">{props.changeSummary}</span>
          </Show>

          {/* Needs follow-up indicator for paused sessions */}
          <Show when={isPaused()}>
            <span class="text-gray-600">•</span>
            <span class="text-brand text-[10px] font-bold animate-pulse">● Needs input</span>
          </Show>

          {/* Pending feedback badge */}
          <Show when={(props.pendingFeedbackCount ?? 0) > 0}>
            <span class="text-gray-600">•</span>
            <FeedbackBadge
              pendingCount={props.pendingFeedbackCount!}
              onClick={() => {
                if (props.onFeedbackClick) props.onFeedbackClick();
              }}
            />
          </Show>
        </div>

        {/* Action buttons */}
        <div class="flex gap-1">
          <Show when={props.canStop}>
            <button
              onClick={e => {
                e.stopPropagation();
                props.onStop();
              }}
              class={`
                px-2.5 py-1 rounded text-[9px]
                bg-red-900/20 text-red-400 border border-red-900/30
                hover:bg-red-900/30 transition-colors
                focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400
                cursor-pointer
              `}
              aria-label="Stop session"
            >
              Stop
            </button>
          </Show>
          <Show when={props.canCancel}>
            <button
              onClick={e => {
                e.stopPropagation();
                props.onCancel();
              }}
              class={`
                px-2.5 py-1 rounded text-[9px]
                bg-gray-800 text-gray-400 border border-gray-700
                hover:bg-gray-700 hover:text-gray-300 transition-colors
                focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400
                cursor-pointer
              `}
              aria-label="Cancel session"
            >
              Cancel
            </button>
          </Show>
        </div>
      </div>

      {/* Milestone progress bar (for running/completed sessions with milestone data) */}
      <Show
        when={
          props.milestoneProgress &&
          (props.sessionStatus === 'running' || props.sessionStatus === 'completed')
        }
      >
        <div class="mb-2 px-1">
          <MilestoneProgressBar data={props.milestoneProgress ?? null} />
        </div>
      </Show>

      {/* Activity lines with icons */}
      <Show when={props.showActivity}>
        <div class="space-y-1.5 pl-1">
          <For each={props.activityLines}>
            {(activity, index) => (
              <Show when={activity}>
                <div
                  class="flex items-center gap-2 text-[10px]"
                  classList={{
                    'text-brand': index() === 0,
                    'text-gray-400': index() !== 0,
                  }}
                  title={activity || ''}
                >
                  <Icon variant="cloud" size="xs" class="text-gray-500 flex-shrink-0" />
                  <span class="truncate">{activity}</span>
                </div>
              </Show>
            )}
          </For>
        </div>
      </Show>
    </article>
  );
};
