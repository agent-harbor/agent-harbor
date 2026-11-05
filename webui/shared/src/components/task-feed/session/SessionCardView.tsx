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

import type { SessionCardViewProps } from '../../../viewmodel/session-card-vm.js';
import { sessionAccountBadges } from '../../../viewmodel/session-account-affinity-vm.js';
import { getStatusDisplay } from './SessionStatusDisplay.js';
import { FeedbackBadge } from './FeedbackBadge.js';
import { PriorityChip, WarmthChip } from '../../inbox/InboxChips.js';
import { Icon } from '../../common/Icon/index.js';
import { MilestoneProgressBar } from '../../task-details/MilestoneProgress.js';

/**
 * Pure presentational view for a session card.
 * Matches the visual style of the TaskManager demo on agent-harbor.com.
 */
export const SessionCardView = (props: SessionCardViewProps) => {
  const statusDisplay = () => getStatusDisplay(props.sessionStatus);
  const accountBadges = () => sessionAccountBadges(props.accountAffinity, Date.now());
  const permittedTitle = () => {
    const permitted = accountBadges().permitted;
    return permitted?.length ? `permitted: ${permitted.join(', ')}` : undefined;
  };

  // Determine if the task is actively running (for pulsing indicator)
  const isRunning = () =>
    !props.awaitingInput &&
    (props.sessionStatus === 'running' || props.sessionStatus === 'provisioning');

  // Determine if the task is paused and waiting for user input
  const isPaused = () => props.sessionStatus === 'paused';

  // The agent is stopped: parked for the user, paused or stopped. Only then
  // does its prompt cache age.
  const agentStopped = () =>
    Boolean(props.awaitingInput) ||
    props.sessionStatus === 'paused' ||
    props.sessionStatus === 'stopped';

  return (
    <article
      data-testid="task-card"
      id={`task-${props.sessionId}`}
      data-task-id={props.sessionId}
      aria-labelledby={`session-heading-${props.sessionId}`}
      aria-selected={props.isSelected}
      class={`
        relative rounded-xl border bg-surface-card
        ${props.showActivity ? 'p-4 pt-5' : 'p-3 pt-4'}
        font-mono text-[11px] leading-relaxed
        shadow-lg transition-all duration-200
        hover:border-default hover:shadow-[0_0_15px_var(--brand-glow)]
      `}
      classList={{
        'ring-2 ring-cyan-400/50 border-cyan-400/50 bg-cyan-500/5 shadow-[0_0_20px_rgba(0,255,247,0.15)]':
          props.isSelected,
        'border-brand/40 shadow-[0_0_15px_rgba(0,255,247,0.1)]': !props.isSelected && isPaused(),
        'border-bdr': !props.isSelected && !isPaused(),
      }}
      tabindex={props.isSelected ? '0' : '-1'}
      onClick={props.onSelect}
      onContextMenu={event => {
        if (!props.canShare || !props.onShare) {
          return;
        }
        event.preventDefault();
        props.onShare();
      }}
    >
      {/* Floating label title - positioned on border like fieldset legend */}
      <div
        class={`
          absolute -top-2 left-3
          max-w-[calc(100%-1.5rem)]
          bg-surface-card px-1.5
          text-[11px] font-bold
          border-x border-surface-page
          transition-colors
        `}
        classList={{
          'bg-cyan-500/5': props.isSelected,
        }}
      >
        <h3 id={`session-heading-${props.sessionId}`} class="truncate">
          <a
            href={props.detailHref}
            data-testid="task-title-link"
            class={`
              block truncate cursor-pointer text-primary
              hover:text-brand hover:underline
              focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400
            `}
            title={props.prompt}
            onClick={e => e.stopPropagation()}
          >
            {props.truncatedPrompt}
          </a>
        </h3>
      </div>

      {/* Metadata row with status indicator */}
      <div class="mb-3 mt-1">
        <div class="flex items-center justify-between gap-3">
          <div class="flex flex-wrap items-center gap-1 text-xs text-muted min-w-0">
            {/* Pulsing status indicator */}
            <Show when={isRunning()}>
              <span
                class={`
                  w-1.5 h-1.5 rounded-full bg-orange-500
                  animate-pulse flex-shrink-0
                `}
                aria-label={`Status: ${props.sessionStatus}`}
              />
            </Show>
            <Show when={!isRunning()}>
              <span
                class={`text-xs flex-shrink-0 ${statusDisplay().color}`}
                aria-label={`Status: ${props.sessionStatus}`}
              >
                {statusDisplay().icon}
              </span>
            </Show>

            <Show when={props.awaitingInput}>
              <span title={props.awaitingInputSource}>
                {props.awaitingInputSource?.startsWith('settle-heuristic:')
                  ? 'Awaiting input (estimated)'
                  : 'Awaiting input'}
              </span>
            </Show>

            {/* Inbox Prioritization M5: the priority chip (not for normal),
                and the cache's state while the agent is stopped, the only
                time it ages (specs/Inbox-Prioritization.md § "Inbox Items"). */}
            <PriorityChip priority={props.priority} />
            <Show when={agentStopped()}>
              <WarmthChip warmth={props.cacheWarmth} serverNowMs={Date.now()} compact />
            </Show>
            <Show when={props.reportedOutcome}>
              <span
                class={props.reportedOutcome === 'done' ? 'text-green-600' : 'text-amber-600'}
                title="The agent's own outcome line; `ah session report` has Agent Harbor's checks"
                data-testid="session-reported-outcome"
              >
                outcome: {props.reportedOutcome}
              </span>
            </Show>
            <Show when={props.failureReason}>
              <span class="text-red-500 truncate" title={props.failureReason}>
                {props.failureReason}
              </span>
            </Show>
            {/* Origin badge: a fleet session's server and executor (M15) */}
            <Show when={props.origin}>
              {origin => (
                <>
                  <span
                    data-testid="session-origin"
                    data-server={origin().server}
                    data-executor={origin().executorId ?? ''}
                    class="rounded border border-brand/40 px-1 text-brand truncate"
                    title={`Runs on the connected server ${origin().server}${
                      origin().executorId ? `, executor ${origin().executorId}` : ''
                    }`}
                  >
                    {origin().server}
                    <Show when={origin().executorId}>
                      {executor => <span class="text-secondary"> / {executor()}</span>}
                    </Show>
                  </span>
                  <span class="text-muted mx-1">·</span>
                </>
              )}
            </Show>
            {/* Host badge: the machine a session another machine registered
                runs on (a direct session; a fleet session shows its origin). */}
            <Show when={!props.origin && props.host}>
              {host => (
                <>
                  <span
                    data-testid="session-host"
                    class="rounded border border-default px-1 text-secondary truncate"
                    title={`Runs on ${host()}`}
                  >
                    {host()}
                  </span>
                  <span class="text-muted mx-1">·</span>
                </>
              )}
            </Show>
            {/* Repo badge */}
            <span class="text-secondary truncate">{props.repoName}</span>
            <span class="text-muted mx-1">·</span>

            {/* Branch badge */}
            <Show when={props.branch}>
              <span class="text-secondary truncate">{props.branch}</span>
              <span class="text-muted mx-1">·</span>
            </Show>

            {/* Agent info */}
            <span class="text-secondary">{props.agentType} (x1)</span>
            <span class="text-muted mx-1">·</span>

            {/* Timestamp */}
            <time datetime={props.createdAtIso} class="text-muted">
              {props.createdAtFormatted}
            </time>

            {/* Delivery indicator for completed sessions */}
            <Show when={props.sessionStatus === 'completed'}>
              <span class="text-muted mx-1">·</span>
              <span class="text-status-success text-xs">✓ merged</span>
            </Show>

            {/* Change summary for completed/terminal sessions */}
            <Show when={props.changeSummary && !isRunning()}>
              <span class="text-muted mx-1">·</span>
              <span class="text-primary">{props.changeSummary}</span>
            </Show>

            {/* Needs follow-up indicator for paused sessions */}
            <Show when={isPaused()}>
              <span class="text-muted mx-1">·</span>
              <span class="text-brand text-xs font-bold animate-pulse">● Needs input</span>
            </Show>

            {/* Account affinity and any live rate-limit wait (`RAR6`). The
                countdown is computed when the card renders; the card
                re-renders on session updates, and the wait's own events
                (`SessionWaitingForRateLimitReset`,
                `SessionRateLimitWaitCompleted`) are such updates, so it does
                not need a timer of its own to stay truthful about *whether*
                a session waits -- only the displayed remainder ages between
                renders. */}
            <Show when={accountBadges().account}>
              <span class="text-muted mx-1">·</span>
              <span class="text-muted text-xs" title={permittedTitle()}>
                {accountBadges().account}
              </span>
            </Show>
            <Show when={accountBadges().switchedFrom}>
              <span class="text-muted text-xs"> (from {accountBadges().switchedFrom})</span>
            </Show>
            <Show when={accountBadges().waiting}>
              <span class="text-muted mx-1">·</span>
              <span class="text-brand text-xs font-bold">{accountBadges().waiting}</span>
            </Show>

            {/* Feedback badge for pending feedback requests */}
            <Show when={props.pendingFeedbackCount && props.pendingFeedbackCount > 0}>
              <span class="text-muted mx-1">·</span>
              <FeedbackBadge pendingCount={props.pendingFeedbackCount!} />
            </Show>
          </div>

          {/* Action buttons - right-aligned, won't collide with metadata */}
          <div class="flex gap-2 flex-shrink-0 ml-3">
            <Show when={props.canShare && props.onShare}>
              <button
                onClick={e => {
                  e.stopPropagation();
                  props.onShare?.();
                }}
                class={`
                  px-2.5 py-1 rounded text-[9px]
                  bg-surface-hover text-secondary border border-bdr
                  hover:bg-surface-overlay hover:text-primary transition-colors
                  focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400
                  cursor-pointer
                `}
                aria-label="Share task"
                data-testid="task-share-button"
              >
                Share
              </button>
            </Show>
            <Show when={props.canStop}>
              <button
                onClick={e => {
                  e.stopPropagation();
                  props.onStop();
                }}
                class={`
                  px-2.5 py-1 rounded text-[9px]
                  bg-red-500/20 text-red-400 border border-red-500/30
                  hover:bg-red-500/30 transition-colors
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
                  bg-surface-hover text-secondary border border-bdr
                  hover:bg-surface-overlay hover:text-primary transition-colors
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

      {/*
        Activity lines with icons.

        Every supplied line gets a row element, INCLUDING the empty padding lines that
        the view model prepends when a session has fewer than three events. This is a
        hard product requirement, not an accident: WebUI-PRD.md §"Active Task Card
        Layout" specifies "Lines 3-5: ALWAYS 3 fixed-height activity rows (never empty,
        never more, never less)" and §"Task Card Live Activity Display" repeats "Always
        3 rows visible" / "Fixed height rows: Each row has a fixed height to prevent UI
        'dancing' as content updates". Skipping empty rows would let the card grow and
        shrink as the first events arrive over SSE — exactly the "dancing" the PRD
        forbids. `min-h-4` (16px) reserves the row box for a blank line; it is a floor
        rather than a fixed `h-4` so that a row can never clip its own 10px text.

        `leading-4` pins the row's line-height to exactly 16px so a POPULATED row is the
        same height as a blank one. Without it the row inherits the card root's
        `leading-relaxed` (unitless 1.625) and a 10px row resolves to 10 × 1.625 =
        16.25px against the blank row's 16px floor — a sub-pixel mismatch, but one that
        makes the PRD's "fixed height rows" only approximately true. 16px still contains
        both children: the icon is `size="xs"` (`w-3 h-3`, 12px) and the text is 10px,
        and the row is a flex container, so its content height is max(12px, 16px line
        box) = 16px, exactly the `min-h-4` floor. Nothing clips.
      */}
      <Show when={props.showActivity}>
        <div class="space-y-1.5 pl-1">
          <For each={props.activityLines}>
            {(activity, index) => (
              <div
                class="flex min-h-4 items-center gap-2 text-[10px] leading-4"
                classList={{
                  'text-brand': index() === 0,
                  'text-secondary': index() !== 0,
                }}
                title={activity || ''}
                data-testid="session-activity-row"
              >
                {/* Blank padding rows reserve height but show no icon or text. */}
                <Show when={activity}>
                  <Icon variant="cloud" size="xs" class="text-muted flex-shrink-0" />
                  <span class="truncate">{activity}</span>
                </Show>
              </div>
            )}
          </For>
        </div>
      </Show>
    </article>
  );
};
