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

import { For, Show, type JSX } from 'solid-js';

import { format, t } from '../../../l10n';
import type { SessionCardViewProps } from '../../../viewmodel/session-card-vm.js';
import type { CompactCostChip } from '../../../viewmodel/watch-stream-vm.js';
import { sessionAccountBadges } from '../../../viewmodel/session-account-affinity-vm.js';
import { STATUS_PILL_CLASS, statusTone } from '../../common/status-tone.js';
import { FeedbackBadge } from './FeedbackBadge.js';
import { PriorityChip, WarmthChip } from '../../inbox/InboxChips.js';
import { MilestoneProgressVM } from '../../../viewmodel/milestone-progress-vm.js';
import { ProgressDot, progressDotTone } from '../../task-details/ProgressDot.js';
import { SessionUpgradeBadges } from '../../common/SessionUpgradeBadges.js';
import { cancelLabel, stopLabel } from '../../task-details/cards/card-labels.js';

/**
 * The status pill's colours, the shared status tone's (common/status-tone);
 * shared with the `TaskCard`.
 */
export function statusPillClass(status: string): string {
  return STATUS_PILL_CLASS[statusTone(status)];
}

/**
 * A session or task status in words, in the current locale: "running" becomes
 * "Running". A status this list does not know is shown capitalized, as it is;
 * shared with the `TaskCard`.
 */
export function sessionStatusLabel(status: string): string {
  switch (status) {
    case 'queued':
      return format(t({ ctx: 'session state' })`Queued`);
    case 'provisioning':
      return format(t({ ctx: 'session state' })`Provisioning`);
    case 'starting':
      return format(t({ ctx: 'session state' })`Starting`);
    case 'running':
      return format(t({ ctx: 'session state' })`Running`);
    case 'resuming':
      return format(t({ ctx: 'session state' })`Resuming`);
    case 'pausing':
      return format(t({ ctx: 'session state' })`Pausing`);
    case 'paused':
      return format(t({ ctx: 'session state' })`Paused`);
    case 'stopping':
      return format(t({ ctx: 'session state' })`Stopping`);
    case 'stopped':
      return format(t({ ctx: 'session state' })`Stopped`);
    case 'interrupted':
      return format(t({ ctx: 'session state' })`Interrupted`);
    case 'completed':
      return format(t({ ctx: 'session state' })`Completed`);
    case 'failed':
      return format(t({ ctx: 'session state' })`Failed`);
    case 'cancelled':
      return format(t({ ctx: 'session state' })`Cancelled`);
    case 'merged':
      return format(t({ ctx: 'session state' })`Merged`);
    default:
      return status.charAt(0).toUpperCase() + status.slice(1);
  }
}

/** "Status: <status>", a status pill's or glyph's accessible name. */
export function statusAccessibleName(status: string): string {
  return format(
    t({ comment: 'status: a session or task status, e.g. running' })`Status: ${status}`,
  );
}

/**
 * A card's action button (Share, Stop, Cancel; DASH-19): the shared small
 * secondary button (app.css). Stop adds `SESSION_CARD_STOP`, its red hover.
 */
export const SESSION_CARD_ACTION = 'btn btn-secondary btn-sm';
export const SESSION_CARD_STOP = 'hover:border-status-error hover:text-status-error-text';

/**
 * The dashboard card's frame (its shape, padding and type size), shared with
 * every card that sits beside a session card: the left sidebar's initiative,
 * conversation and history cards when it is widened (WHOME-AREQ3).
 */
export const SESSION_CARD_FRAME =
  'relative rounded-lg border px-4 py-3 text-xs leading-relaxed transition-colors';

/**
 * The card grid, one rule for every grid of these cards (the dashboard's tasks
 * and sessions, the widened left sidebar): masonry columns of at least 20 rem
 * (320 px), as many as fit and stretched to the width, so a wide window gets a
 * further column instead of an empty band at its right. CSS `columns`: a short
 * card sits right under the card above it, so a tall card leaves no void
 * beside it, and the cards read (and tab) down one column, then the next.
 * Gutters of 8 px both ways.
 */
export const CARD_GRID = 'columns-[20rem] gap-2 *:mb-2 *:break-inside-avoid';

/**
 * The one card surface (session, AREQ, settings, portal and admin cards): the
 * raised fill inside the structural hairline (`border-bdr`, 1.2-1.7:1), not
 * the control edge, so the bordered controls a card holds stay the only strong
 * edges in it (Design-System.md, "Borders"; DASH-54/56/66).
 */
export const SESSION_CARD_SURFACE = 'border-bdr bg-surface-elevated';

/**
 * The selected card's cue, the selected sidebar row's (LSB-20): a brand tint
 * with the brand edge (DASH-24), no left edge bar (Design-System.md, "No
 * left edge accent bars"). No ring: a ring is keyboard focus (`CARD_FOCUS`),
 * so the two never look alike.
 */
export const SESSION_CARD_SELECTED = 'border-brand bg-brand/[0.06]';

/** A card's keyboard focus: the 2 px brand ring, only on `:focus-visible`. */
export const CARD_FOCUS =
  ' focus-ring focus-visible:ring-offset-2 focus-visible:ring-offset-surface-page';

/**
 * The frame's surface by what the person has to do about the card, shared
 * with the `TaskCard`, the draft card and the left sidebar's cards: selected
 * (`SESSION_CARD_SELECTED`), else `SESSION_CARD_SURFACE`. A waiting, failed,
 * paused or done card keeps the neutral surface: its status pill (and the
 * "Needs input" banner of a waiting card) say so, never a left edge bar
 * (Design-System.md, "No left edge accent bars"); a page-coloured card read
 * as a hole, an amber-filled one as an alert.
 */
export function sessionCardSurface(state: {
  selected?: boolean;
  waiting?: boolean;
  status?: string;
}): string {
  if (state.selected) return SESSION_CARD_SELECTED;
  return SESSION_CARD_SURFACE;
}

/**
 * The "Needs input" banner of a card whose agent waits for the person, shared
 * by the session card and the `TaskCard`: the waiting tone's tinted strip with
 * a pulsing dot, and what the agent asks when the card has it.
 */
export function CardNeedsInput(props: {
  preview?: string | undefined;
  /** The type size of the card's meta rows (13 px on a hero card). */
  textClass?: string;
}): JSX.Element {
  const text = () => props.textClass ?? 'text-xs';
  return (
    <div
      class="mb-1.5 ms-6 flex items-center gap-1.5 rounded border border-status-waiting/25 bg-status-waiting-bg px-2 py-1"
      data-testid="card-needs-input"
    >
      <span class="h-1.5 w-1.5 flex-shrink-0 animate-pulse rounded-full bg-status-waiting motion-reduce:animate-none" />
      <span class={`${text()} font-medium text-status-waiting-text`}>{format(t`Needs input`)}</span>
      <Show when={props.preview}>
        <span class={`${text()} min-w-0 flex-1 truncate text-status-waiting-text`} dir="auto">
          — {props.preview}
        </span>
      </Show>
    </div>
  );
}

/**
 * A card's actions, right aligned under it, shared by the session card and the
 * `TaskCard`: Share, Stop, Cancel in that order, each where the card offers it
 * (WebUI-PRD "Quick actions: Stop, Cancel (contextual)"; DASH-19).
 */
export function CardActions(props: {
  onShare?: (() => void) | undefined;
  onStop?: (() => void) | undefined;
  onCancel?: (() => void) | undefined;
  /** The gap above the row (more on a hero card). */
  class?: string;
}): JSX.Element {
  const run = (event: MouseEvent, action: (() => void) | undefined) => {
    event.stopPropagation();
    action?.();
  };
  return (
    <Show when={props.onShare || props.onStop || props.onCancel}>
      <div class={`flex justify-end gap-2 ${props.class ?? 'mt-1.5'}`}>
        <Show when={props.onShare}>
          <button
            type="button"
            onClick={e => run(e, props.onShare)}
            class={SESSION_CARD_ACTION}
            aria-label={format(t`Share task`)}
            data-testid="task-share-button"
          >
            {format(t({ ctx: 'verb' })`Share`)}
          </button>
        </Show>
        <Show when={props.onStop}>
          <button
            type="button"
            onClick={e => run(e, props.onStop)}
            class={`${SESSION_CARD_ACTION} ${SESSION_CARD_STOP}`}
            aria-label={format(t`Stop session`)}
          >
            {stopLabel()}
          </button>
        </Show>
        <Show when={props.onCancel}>
          <button
            type="button"
            onClick={e => run(e, props.onCancel)}
            class={SESSION_CARD_ACTION}
            aria-label={format(t`Cancel session`)}
          >
            {cancelLabel()}
          </button>
        </Show>
      </div>
    </Show>
  );
}

/**
 * A card's status glyph, shared with the `TaskCard` (one card family, DASH-20):
 * the shared status ring (ProgressDot), 12 px in a 16 px slot so every title
 * starts at the same x, pulsing while the session runs.
 */
export function CardStatusGlyph(props: { status: string; running?: boolean }): JSX.Element {
  return (
    <span class="flex h-[18px] w-4 flex-shrink-0 items-center justify-center">
      <ProgressDot
        tone={progressDotTone(props.status)}
        size={12}
        pulse={Boolean(props.running)}
        title={statusAccessibleName(props.status)}
        testId="session-status-dot"
      />
    </span>
  );
}

/** What an activity row shows, by the kind of event (DASH-50). */
export type CardActivityKind = 'thinking' | 'tool' | 'file_edit' | 'read';

/** A 12 px line icon per kind; told apart by shape, not by a status hue. */
const ACTIVITY_ICON: Record<CardActivityKind, string> = {
  // A spark: the agent thinking.
  thinking: 'M12 3l1.8 5.2L19 10l-5.2 1.8L12 17l-1.8-5.2L5 10l5.2-1.8z',
  // A prompt: a tool or a command.
  tool: 'M5 7l5 5-5 5M12 18h7',
  // A pencil: a file edit.
  file_edit: 'M15.5 4.5l4 4L9 19H5v-4z',
  // An eye: a read.
  read: 'M2 12s3.6-6.5 10-6.5S22 12 22 12s-3.6 6.5-10 6.5S2 12 2 12zM12 14.5a2.5 2.5 0 100-5 2.5 2.5 0 000 5z',
};

/** The kind of a session card's activity line, from its prefix (`state/types`). */
export function activityKindOf(line: string): CardActivityKind | undefined {
  if (line.startsWith('Thoughts:')) return 'thinking';
  if (line.startsWith('Tool usage:')) return 'tool';
  if (line.startsWith('File edits:')) return 'file_edit';
  if (line.startsWith('Read')) return 'read';
  return undefined;
}

/**
 * One activity row of a card, shared by the session card and the `TaskCard`
 * (one card family, DASH-20/50): a 12 px icon in a fixed 14 px column, the
 * text at 12 px on a 20 px line, and the elapsed time when there is one. A
 * blank row (no text) keeps the row's height and shows nothing.
 */
export function CardActivityRow(props: {
  text: string;
  kind?: CardActivityKind | undefined;
  elapsed?: string | undefined;
  /** The newest row: the primary text colour. */
  emphasis?: boolean;
  testId?: string;
}): JSX.Element {
  return (
    <div
      class="flex min-h-5 items-center gap-1.5 text-xs leading-5"
      classList={{ 'text-primary': Boolean(props.emphasis), 'text-secondary': !props.emphasis }}
      title={props.text || undefined}
      data-testid={props.testId}
    >
      <Show when={props.text}>
        <span class="flex w-3.5 flex-shrink-0 justify-center text-muted" aria-hidden="true">
          <Show when={props.kind} fallback={<span class="h-1.5 w-1.5 rounded-full bg-current" />}>
            {kind => (
              <svg
                class="h-3 w-3"
                fill="none"
                stroke="currentColor"
                stroke-width="2"
                stroke-linecap="round"
                stroke-linejoin="round"
                viewBox="0 0 24 24"
              >
                <path d={ACTIVITY_ICON[kind()]} />
              </svg>
            )}
          </Show>
        </span>
        <span class="min-w-0 flex-1 truncate" dir="auto">
          {props.text}
        </span>
        <Show when={props.elapsed}>
          <span class="flex-shrink-0 font-mono tabular-nums text-muted">{props.elapsed}</span>
        </Show>
      </Show>
    </div>
  );
}

/**
 * A card's progress row, shared by the session card and the `TaskCard`: a
 * 64 px track (96 px on a hero card) with the part done (the running blue,
 * green when done, red when blocked), the count, then what is under way.
 */
export function CardProgressRow(props: {
  percent: number;
  count: string;
  label?: string | null | undefined;
  state: 'active' | 'done' | 'blocked';
  wide?: boolean;
  /** Both ratios ("9 of 19 deliverables · 0 of 3 milestones"), the row's tooltip. */
  summary?: string | undefined;
  /** Opens the milestones (the bar and the count become one button). */
  onClick?: (() => void) | undefined;
}): JSX.Element {
  const fill = () =>
    props.state === 'done'
      ? 'bg-status-success'
      : props.state === 'blocked'
        ? 'bg-status-error'
        : 'bg-status-active';
  const bar = () => (
    <>
      <span
        class={`${props.wide ? 'h-2 w-24' : 'h-1.5 w-16'} flex-shrink-0 overflow-hidden rounded-full bg-surface-inset ring-1 ring-inset ring-bdr-interactive`}
      >
        <span
          class={`block h-full rounded-full ${fill()}`}
          style={{ width: `${Math.max(0, Math.min(100, props.percent))}%` }}
        />
      </span>
      <span class="flex-shrink-0 font-mono tabular-nums text-muted group-hover:text-secondary">
        {props.count}
      </span>
    </>
  );
  return (
    <div class="flex min-w-0 items-center gap-2 text-xs" data-testid="card-progress-row">
      <Show
        when={props.onClick}
        fallback={
          <span class="flex items-center gap-1.5" title={props.summary}>
            {bar()}
          </span>
        }
      >
        <button
          type="button"
          class="group flex cursor-pointer items-center gap-1.5"
          title={
            props.summary
              ? (() => {
                  const summary = props.summary;
                  return format(
                    t({
                      comment:
                        'summary: the progress ratios, e.g. 9 of 19 deliverables · 0 of 3 milestones',
                    })`${summary} — view milestones & sessions`,
                  );
                })()
              : format(t`View milestones & sessions`)
          }
          onClick={event => {
            event.stopPropagation();
            props.onClick?.();
          }}
        >
          {bar()}
        </button>
      </Show>
      <Show when={props.label}>
        <span class="min-w-0 truncate text-muted">· {props.label}</span>
      </Show>
    </div>
  );
}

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
  /** Rows inside the card's frame, under its actions (the left sidebar's sub-sessions). */
  footer?: JSX.Element;
}

export const SessionCardView = (props: SessionCardViewProps & SessionCardWatchViewProps) => {
  const accountBadges = () => sessionAccountBadges(props.accountAffinity, Date.now());
  const permittedTitle = () => {
    const permitted = accountBadges().permitted;
    if (!permitted?.length) return undefined;
    const accounts = permitted.join(', ');
    return format(
      t({
        comment: 'accounts: the comma-separated accounts the session may use',
      })`permitted: ${accounts}`,
    );
  };

  // The milestone progress, in the progress row the TaskCard shares.
  const progress = () => new MilestoneProgressVM(props.milestoneProgress ?? null);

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
  const surfaceClass = () =>
    sessionCardSurface({
      selected: Boolean(props.isSelected),
      waiting: Boolean(props.awaitingInput),
      status: props.sessionStatus,
    });

  return (
    <article
      ref={element => props.rootRef?.(element)}
      data-testid="task-card"
      id={`task-${props.sessionId}`}
      data-task-id={props.sessionId}
      aria-labelledby={`session-heading-${props.sessionId}`}
      aria-selected={props.isSelected}
      class={`${SESSION_CARD_FRAME} cursor-pointer ${CARD_FOCUS} ${surfaceClass()}`}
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
        <CardStatusGlyph status={props.sessionStatus} running={isRunning()} />
        <h3
          id={`session-heading-${props.sessionId}`}
          class="line-clamp-2 flex-1 text-[13px] font-semibold leading-snug text-primary/90"
        >
          <a
            href={props.detailHref}
            data-testid="task-title-link"
            dir="auto"
            class={`
              cursor-pointer hover:text-brand hover:underline
               focus-ring
            `}
            title={props.nameTitle ? props.prompt || props.truncatedPrompt : props.prompt}
            data-named={props.nameTitle ? 'true' : undefined}
            onClick={e => e.stopPropagation()}
          >
            {/* SH-AREQ6 (operator, 2026-11-30): a session holding a handle is
                titled by it in full; its prompt or description goes to the
                tooltip. */}
            {props.nameTitle ?? props.truncatedPrompt}
          </a>
        </h3>
      </div>

      {/* The status pill, the agent and what the person should notice */}
      <div
        class="mb-1.5 flex min-w-0 flex-wrap items-center gap-1.5 ps-6 text-xs"
        data-testid="session-card-status-line"
      >
        <span class={statusPillClass(props.sessionStatus)}>
          {sessionStatusLabel(props.sessionStatus)}
        </span>
        <span class="min-w-0 truncate text-secondary">
          {(() => {
            const agent = props.agentType;
            return format(
              t({ comment: 'agent: the agent type, e.g. claude; x1: one instance' })`${agent} (x1)`,
            );
          })()}
        </span>

        <Show when={props.awaitingInput}>
          <span class="text-status-waiting-text" title={props.awaitingInputSource}>
            {props.awaitingInputSource?.startsWith('settle-heuristic:')
              ? format(t`Awaiting input (estimated)`)
              : format(t`Awaiting input`)}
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
            class={
              props.reportedOutcome === 'done'
                ? 'text-status-success-text'
                : 'text-status-waiting-text'
            }
            title={format(
              t`The agent's own outcome line; \`ah session report\` has Agent Harbor's checks`,
            )}
            data-testid="session-reported-outcome"
          >
            {(() => {
              const outcome = props.reportedOutcome;
              return format(
                t({
                  comment: 'outcome: the agent’s reported outcome keyword, e.g. done, blocked',
                })`outcome: ${outcome}`,
              );
            })()}
          </span>
        </Show>
        <Show when={props.failureReason}>
          <span class="truncate text-status-error-text" dir="auto" title={props.failureReason}>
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
              dir="ltr"
              title={(() => {
                const server = origin().server;
                const executor = origin().executorId;
                return executor
                  ? format(
                      t({
                        comment: 'server: the fleet server host; executor: the executor id on it',
                      })`Runs on the connected server ${server}, executor ${executor}`,
                    )
                  : format(
                      t({
                        comment: 'server: the fleet server host',
                      })`Runs on the connected server ${server}`,
                    );
              })()}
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
              dir="ltr"
              title={(() => {
                const machine = host();
                return format(
                  t({ comment: 'machine: the host name the session runs on' })`Runs on ${machine}`,
                );
              })()}
            >
              {host()}
            </span>
          )}
        </Show>
      </div>

      {/* Where and when: the repository, the branch and the time, then what
          came of it */}
      <div
        class="mb-1.5 flex min-w-0 flex-wrap items-center gap-1 ps-6 text-xs text-muted"
        data-testid="session-card-meta"
      >
        {/* The handle in the meta line only when it no longer titles the
            card: a superseded one, struck through (WSID-AREQ1). */}
        <Show when={props.nameTitle ? undefined : props.handle}>
          {handle => (
            <>
              <span
                class={`min-w-0 max-w-full truncate font-mono text-secondary ${
                  handle().superseded ? 'line-through opacity-70' : ''
                }`}
                title={
                  handle().superseded
                    ? (() => {
                        const name = handle().text;
                        return format(
                          t({
                            comment: 'name: a session handle the session no longer holds',
                          })`${name} (this session no longer holds this handle)`,
                        );
                      })()
                    : handle().text
                }
                dir="ltr"
                data-testid="session-handle"
                data-superseded={handle().superseded ? 'true' : 'false'}
              >
                {handle().text}
              </span>
              <span class="mx-0.5">·</span>
            </>
          )}
        </Show>
        <span class="truncate text-secondary" dir="ltr">
          {props.repoName}
        </span>
        <Show when={props.branch}>
          <span class="mx-0.5">·</span>
          <span class="truncate text-secondary" dir="ltr">
            {props.branch}
          </span>
        </Show>
        <span class="mx-0.5">·</span>
        <time datetime={props.createdAtIso}>{props.createdAtFormatted}</time>

        {/* Delivery indicator for completed sessions */}
        <Show when={props.sessionStatus === 'completed'}>
          <span class="mx-0.5">·</span>
          <span class="text-status-success-text">{format(t`✓ merged`)}</span>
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
          <span>
            {' '}
            {(() => {
              const account = accountBadges().switchedFrom;
              return format(
                t({
                  comment: 'account: the account the session switched away from',
                })`(from ${account})`,
              );
            })()}
          </span>
        </Show>
        <Show when={accountBadges().waiting}>
          <span class="mx-0.5">·</span>
          <span class="text-status-waiting-text">{accountBadges().waiting}</span>
        </Show>

        {/* Feedback badge for pending feedback requests */}
        <Show when={props.pendingFeedbackCount && props.pendingFeedbackCount > 0}>
          <span class="mx-0.5">·</span>
          <FeedbackBadge pendingCount={props.pendingFeedbackCount!} />
        </Show>

        {/* Compact cost chip: the session's cost in subscription-equivalent dollars (WUI-AREQ1),
            the figure alone, no rate and no popup */}
        <Show when={props.costChip}>
          <span
            data-testid="session-cost-chip"
            class="ms-auto whitespace-nowrap text-muted"
            aria-label={props.costChip!.ariaLabel}
            title={props.costChip!.title}
          >
            {props.costChip!.text}
          </span>
        </Show>
      </div>

      {/* Needs follow-up: a paused session waits for the person */}
      <Show when={isPaused()}>
        <CardNeedsInput />
      </Show>

      {/* Milestone progress bar (for running/completed sessions with milestone data) */}
      <Show
        when={
          props.milestoneProgress &&
          (props.sessionStatus === 'running' || props.sessionStatus === 'completed')
        }
      >
        <Show when={progress().hasData}>
          <div class="mb-1.5 ps-6">
            <CardProgressRow
              percent={progress().progressPercent}
              count={progress().progressText}
              summary={progress().progressSummary}
              label={progress().currentMilestoneLabel}
              state={progress().barState}
            />
          </div>
        </Show>
      </Show>

      {/*
        Activity lines: the shared row (CardActivityRow), the TaskCard's.

        Every supplied line gets a row element, INCLUDING the empty padding lines that
        the view model prepends when a session has fewer than three events. This is a
        hard product requirement, not an accident: WebUI-PRD.md §"Active Task Card
        Layout" specifies "Lines 3-5: ALWAYS 3 fixed-height activity rows (never empty,
        never more, never less)" and §"Task Card Live Activity Display" repeats "Always
        3 rows visible" / "Fixed height rows: Each row has a fixed height to prevent UI
        'dancing' as content updates". Skipping empty rows would let the card grow and
        shrink as the first events arrive over SSE — exactly the "dancing" the PRD
        forbids. A row is `min-h-5` with `leading-5`: a blank row and a populated one
        (12 px text, a 12 px icon) are both exactly 20 px.
      */}
      <Show when={props.showActivity}>
        <div class="mt-1.5 space-y-0.5 ps-6" data-testid="session-activity-rows">
          <For each={props.activityLines}>
            {(activity, index) => (
              <CardActivityRow
                text={activity}
                kind={activityKindOf(activity)}
                emphasis={index() === 0}
                testId="session-activity-row"
              />
            )}
          </For>
        </div>
      </Show>

      {/* Actions, right aligned under the card */}
      <CardActions
        onShare={props.canShare && props.onShare ? () => props.onShare?.() : undefined}
        onStop={props.canStop ? () => props.onStop() : undefined}
        onCancel={props.canCancel ? () => props.onCancel() : undefined}
      />
      <Show when={props.footer}>
        {/* Its rows open what they show, not the card. */}
        <div
          class="-mx-3 mt-2 border-t border-bdr-subtle pt-1"
          onClick={event => event.stopPropagation()}
        >
          {props.footer}
        </div>
      </Show>
    </article>
  );
};
