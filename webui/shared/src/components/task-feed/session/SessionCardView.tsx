/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SessionCardView — Pure presentational component for a session card.
 *
 * The look is the `TaskCard`'s, the reviewed dashboard design (specs/
 * WebUI-Testing-Architecture.md, WTA-AREQ9, slice 3b): a title row with a
 * status glyph, a status pill and the agent, one line of metadata, the
 * milestone progress, the activity rows and the actions. Every datum and action
 * the card carried is kept (priority and warmth chips, origin and host,
 * reported outcome, account and rate-limit badges, feedback badge, change
 * summary, share, stop and cancel), and nothing is invented for a session that
 * has no data for it: a milestone or a summary that is not there is not shown.
 */

import { For, Show } from 'solid-js';

import type { SessionCardViewProps } from '../../../viewmodel/session-card-vm.js';
import type { CompactCostChip } from '../../../viewmodel/watch-stream-vm.js';
import { sessionAccountBadges } from '../../../viewmodel/session-account-affinity-vm.js';
import { getStatusDisplay } from './SessionStatusDisplay.js';
import { FeedbackBadge } from './FeedbackBadge.js';
import { PriorityChip, WarmthChip } from '../../inbox/InboxChips.js';
import { Icon } from '../../common/Icon/index.js';
import { MilestoneProgressBar } from '../../task-details/MilestoneProgress.js';
import { SessionUpgradeBadges } from '../../common/SessionUpgradeBadges.js';

/** The status pill's colours: the TaskCard's, by the family a status belongs to. */
function statusPillClass(status: string): string {
  switch (status) {
    case 'running':
    case 'provisioning':
    case 'resuming':
    case 'completed':
      return 'border-emerald-500/20 bg-emerald-500/10 text-emerald-300';
    case 'paused':
    case 'pausing':
    case 'stopping':
      return 'border-amber-500/20 bg-amber-500/10 text-amber-300';
    case 'failed':
    case 'cancelled':
      return 'border-red-500/25 bg-red-500/10 text-red-300';
    default:
      return 'border-gray-500/20 bg-gray-500/10 text-gray-300';
  }
}

/** "running" becomes "Running". */
const statusLabel = (status: string): string => status.charAt(0).toUpperCase() + status.slice(1);

/** Small action buttons, in the TaskCard's Stop button style. */
const ACTION_BUTTON = `
  cursor-pointer rounded border border-white/[0.12] bg-white/[0.05] px-2.5 py-0.5 text-[10px]
  text-gray-300 transition-colors
  focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400
`;

/**
 * The dashboard card's frame (its shape, padding and type size), shared with
 * every card that sits beside a session card: the left sidebar's initiative,
 * conversation and history cards when it is widened (WHOME-AREQ3).
 */
export const SESSION_CARD_FRAME =
  'relative rounded-lg border px-4 py-3 text-[11px] leading-relaxed transition-colors hover:border-white/[0.14]';

/** The frame's surface for a card in no particular state. */
export const SESSION_CARD_SURFACE = 'border-white/[0.08] bg-white/[0.05]';

/**
 * Pure presentational view for a session card.
 */
/**
 * The compact cost chip and the card's root element (M12a; WebUI-PRD.md § Where the
 * figures come from). The chip is the one dollar figure a card shows, and only when
 * the page has one for the card; `rootRef` lets the page watch the card's visibility.
 */
export interface SessionCardWatchViewProps {
  costChip?: CompactCostChip | null;
  rootRef?: (element: HTMLElement) => void;
}

export const SessionCardView = (props: SessionCardViewProps & SessionCardWatchViewProps) => {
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
    props.sessionStatus === 'stopped' ||
    props.sessionStatus === 'interrupted';

  // The card's surface follows what the person has to do about it.
  const surfaceClass = () => {
    if (props.isSelected) {
      return 'border-cyan-400/50 bg-cyan-500/5 ring-2 ring-cyan-400/50 shadow-[0_0_20px_rgba(0,255,247,0.15)]';
    }
    if (props.awaitingInput || isPaused()) return 'border-amber-500/25 bg-amber-500/[0.06]';
    if (props.sessionStatus === 'failed') {
      return 'border-white/[0.08] bg-white/[0.05] border-l-2 border-l-red-500/40';
    }
    if (props.sessionStatus === 'completed') return 'border-white/[0.06] bg-white/[0.03]';
    return SESSION_CARD_SURFACE;
  };

  return (
    <article
      ref={element => props.rootRef?.(element)}
      data-testid="task-card"
      id={`task-${props.sessionId}`}
      data-task-id={props.sessionId}
      aria-labelledby={`session-heading-${props.sessionId}`}
      aria-selected={props.isSelected}
      class={`${SESSION_CARD_FRAME} cursor-pointer ${surfaceClass()}`}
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
      {/* Title row: the status glyph and the prompt */}
      <div class="mb-1.5 flex items-start gap-2">
        <Show
          when={isRunning()}
          fallback={
            <span
              class={`mt-0.5 w-3.5 flex-shrink-0 text-center text-xs ${statusDisplay().color}`}
              aria-label={`Status: ${props.sessionStatus}`}
            >
              {statusDisplay().icon}
            </span>
          }
        >
          <span
            class="mt-1.5 h-2 w-2 flex-shrink-0 animate-pulse rounded-full bg-emerald-400"
            aria-label={`Status: ${props.sessionStatus}`}
          />
        </Show>
        <h3
          id={`session-heading-${props.sessionId}`}
          class="line-clamp-2 flex-1 text-[13px] font-semibold leading-snug text-primary/90"
        >
          <a
            href={props.detailHref}
            data-testid="task-title-link"
            class={`
              cursor-pointer hover:text-brand hover:underline
              focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400
            `}
            title={props.prompt}
            onClick={e => e.stopPropagation()}
          >
            {props.truncatedPrompt}
          </a>
        </h3>
      </div>

      {/* The status pill, the agent and what the person should notice */}
      <div
        class="mb-1.5 flex min-w-0 flex-wrap items-center gap-1.5 pl-5 text-[10px]"
        data-testid="session-card-status-line"
      >
        <span
          class={`rounded border px-1.5 py-0.5 font-medium ${statusPillClass(props.sessionStatus)}`}
        >
          {statusLabel(props.sessionStatus)}
        </span>
        <span class="min-w-0 truncate text-white/40">{props.agentType} (x1)</span>

        <Show when={props.awaitingInput}>
          <span class="text-amber-300" title={props.awaitingInputSource}>
            {props.awaitingInputSource?.startsWith('settle-heuristic:')
              ? 'Awaiting input (estimated)'
              : 'Awaiting input'}
          </span>
        </Show>

        {/* Live Upgrades: reconnecting after a daemon restart, and the
            upgrade state `ah session list` prints in its UPGRADE column. */}
        <SessionUpgradeBadges state={props.upgradeState} />

        {/* Inbox Prioritization M5: the priority chip (not for normal), and the
            cache's state while the agent is stopped, the only time it ages
            (specs/Inbox-Prioritization.md § "Inbox Items"). */}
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
          <span class="truncate text-red-500" title={props.failureReason}>
            {props.failureReason}
          </span>
        </Show>
        {/* Origin badge: a fleet session's server and executor (M15) */}
        <Show when={props.origin}>
          {origin => (
            <span
              data-testid="session-origin"
              data-server={origin().server}
              data-executor={origin().executorId ?? ''}
              class="truncate rounded border border-brand/40 px-1 text-brand"
              title={`Runs on the connected server ${origin().server}${
                origin().executorId ? `, executor ${origin().executorId}` : ''
              }`}
            >
              {origin().server}
              <Show when={origin().executorId}>
                {executor => <span class="text-secondary"> / {executor()}</span>}
              </Show>
            </span>
          )}
        </Show>
        {/* Host badge: the machine a session another machine registered runs on
            (a direct session; a fleet session shows its origin). */}
        <Show when={!props.origin && props.host}>
          {host => (
            <span
              data-testid="session-host"
              class="truncate rounded border border-default px-1 text-secondary"
              title={`Runs on ${host()}`}
            >
              {host()}
            </span>
          )}
        </Show>
      </div>

      {/* Where and when: the repository, the branch and the time, then what
          came of it */}
      <div
        class="mb-1.5 flex min-w-0 flex-wrap items-center gap-1 pl-5 text-[10px] text-muted"
        data-testid="session-card-meta"
      >
        <Show when={props.handle}>
          {handle => (
            <>
              <span
                class={`min-w-0 max-w-full truncate font-mono text-secondary ${
                  handle().superseded ? 'line-through opacity-70' : ''
                }`}
                title={
                  handle().superseded
                    ? `${handle().text} (this session no longer holds this handle)`
                    : handle().text
                }
                data-testid="session-handle"
                data-superseded={handle().superseded ? 'true' : 'false'}
              >
                {handle().text}
              </span>
              <span class="mx-0.5">·</span>
            </>
          )}
        </Show>
        <span class="truncate text-secondary">{props.repoName}</span>
        <Show when={props.branch}>
          <span class="mx-0.5">·</span>
          <span class="truncate text-secondary">{props.branch}</span>
        </Show>
        <span class="mx-0.5">·</span>
        <time datetime={props.createdAtIso}>{props.createdAtFormatted}</time>

        {/* Delivery indicator for completed sessions */}
        <Show when={props.sessionStatus === 'completed'}>
          <span class="mx-0.5">·</span>
          <span class="text-status-success">✓ merged</span>
        </Show>

        {/* Change summary for completed/terminal sessions */}
        <Show when={props.changeSummary && !isRunning()}>
          <span class="mx-0.5">·</span>
          <span class="text-primary">{props.changeSummary}</span>
        </Show>

        {/* Account affinity and any live rate-limit wait (`RAR6`). The countdown
            is computed when the card renders; the card re-renders on session
            updates, and the wait's own events
            (`SessionWaitingForRateLimitReset`, `SessionRateLimitWaitCompleted`)
            are such updates, so it does not need a timer of its own to stay
            truthful about *whether* a session waits -- only the displayed
            remainder ages between renders. */}
        <Show when={accountBadges().account}>
          <span class="mx-0.5">·</span>
          <span title={permittedTitle()}>{accountBadges().account}</span>
        </Show>
        <Show when={accountBadges().switchedFrom}>
          <span> (from {accountBadges().switchedFrom})</span>
        </Show>
        <Show when={accountBadges().waiting}>
          <span class="mx-0.5">·</span>
          <span class="font-bold text-brand">{accountBadges().waiting}</span>
        </Show>

        {/* Feedback badge for pending feedback requests */}
        <Show when={props.pendingFeedbackCount && props.pendingFeedbackCount > 0}>
          <span class="mx-0.5">·</span>
          <FeedbackBadge pendingCount={props.pendingFeedbackCount!} />
        </Show>

        {/* Compact cost chip: the figure alone, no rate and no popup (WUI-AREQ1 exception) */}
        <Show when={props.costChip}>
          <span
            data-testid="session-cost-chip"
            class="ml-auto whitespace-nowrap text-[10px] text-zinc-400"
            aria-label={props.costChip!.ariaLabel}
          >
            {props.costChip!.text}
          </span>
        </Show>
      </div>

      {/* Needs follow-up: a paused session waits for the person */}
      <Show when={isPaused()}>
        <div
          class={`
            mb-1.5 ml-5 flex items-center gap-1.5 rounded border border-amber-500/15
            bg-amber-500/[0.08] px-2 py-1
          `}
        >
          <span class="h-1.5 w-1.5 animate-pulse rounded-full bg-amber-400" />
          <span class="text-[10px] font-medium text-amber-400">Needs input</span>
        </div>
      </Show>

      {/* Milestone progress bar (for running/completed sessions with milestone data) */}
      <Show
        when={
          props.milestoneProgress &&
          (props.sessionStatus === 'running' || props.sessionStatus === 'completed')
        }
      >
        <div class="mb-1.5 pl-5">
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
        <div class="mt-1.5 space-y-0.5 pl-5" data-testid="session-activity-rows">
          <For each={props.activityLines}>
            {(activity, index) => (
              <div
                class="flex min-h-4 items-center gap-1.5 text-[10px] leading-4"
                classList={{
                  'text-gray-300': index() === 0,
                  'text-gray-400': index() !== 0,
                }}
                title={activity || ''}
                data-testid="session-activity-row"
              >
                {/* Blank padding rows reserve height but show no icon or text. */}
                <Show when={activity}>
                  <Icon variant="cloud" size="xs" class="flex-shrink-0 text-muted" />
                  <span class="flex-1 truncate">{activity}</span>
                </Show>
              </div>
            )}
          </For>
        </div>
      </Show>

      {/* Actions, right-aligned under the card */}
      <Show when={(props.canShare && props.onShare) || props.canStop || props.canCancel}>
        <div class="mt-1.5 flex justify-end gap-2">
          <Show when={props.canShare && props.onShare}>
            <button
              onClick={e => {
                e.stopPropagation();
                props.onShare?.();
              }}
              class={`${ACTION_BUTTON} hover:bg-white/[0.1] hover:text-primary`}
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
              class={`${ACTION_BUTTON} hover:border-red-500/25 hover:bg-red-500/15 hover:text-red-400`}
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
              class={`${ACTION_BUTTON} hover:bg-white/[0.1] hover:text-primary`}
              aria-label="Cancel session"
            >
              Cancel
            </button>
          </Show>
        </div>
      </Show>
    </article>
  );
};
