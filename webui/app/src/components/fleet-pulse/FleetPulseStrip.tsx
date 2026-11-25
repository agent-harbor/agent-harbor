/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet pulse strip: the WebUI's glance presentation of the fleet
 * summary (specs/Fleet-Balance/Fleet-Summary.md § WebUI presentation → The
 * strip), at the left of the sidebar's top row, the + New button at its
 * right. Three tiles, each its own rounded button on the inset surface like
 * + New beside them, spaced by the one `pulse` gap that also parts the last
 * tile from + New (the operator, 2026-11-24), so the row reads [sessions]
 * [tok/s] [cpu] [+ New] evenly spaced. Each tile is a value over a
 * word-sized time series of the last hour, and opens the fleet dialog on its
 * factor's drill-down (sessions on the operator, tok/s on inference, cpu on
 * compute); a click between the tiles opens the overview:
 *
 * - **sessions**: the working sessions (the tray badge's number) and how
 *   quickly you answer (a reply arrow and the median answer time; an
 *   hourglass and the longest wait now, until the server records answers);
 *   below, the working sessions and, dashed in the waiting colour, the
 *   sessions waiting for your input, on one scale. The waiting count itself
 *   is the inbox bell's, in the status bar (the operator, 2026-11-24);
 * - **tok/s**: the burn rate against its target, drawn as a thin solid line
 *   at two thirds of the height, and a glyph that says below, on or above
 *   the target without colour;
 * - **cpu** (the operator, 2026-11-25): the average CPU load of the online
 *   executors and their status (a green count when all are online, else the
 *   red offline count), over the last hour's average, highest and lowest
 *   load as lines against the ideal, anything above it shaded warning to
 *   error; from a row width of 250 px.
 *
 * The three tiles are equal thirds of the strip at every width (the
 * operator, 2026-11-24), and nothing in them truncates: each value has a
 * compact form that fits a third at the narrowest width that shows it
 * (Fleet-Summary.md § The top row → Widths; the `StripFits` story checks
 * both). The row is the CSS container (`@container/pulse`); it keeps
 * LSB-45's 34 px height, so LSB-52's header alignment holds. Renders only
 * from its ViewModel.
 */

import { Match, Show, Switch, type JSX } from 'solid-js';

import { CpuLoadChart } from '@agent-harbor/webui-shared/components/charts/CpuLoadChart';
import { fmtLoad } from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-series';
import { Sparkline } from '@agent-harbor/webui-shared/components/charts/Sparkline';
import { STATUS_TEXT_CLASS } from '@agent-harbor/webui-shared/components/common/status-tone';

import type { BurnView, DialogView, FleetPulseVM } from './fleet-pulse-vm';

/**
 * The left sidebar's top row height (the tiles and + New): the sidebars'
 * shared header band (`--spacing-sidebar-header`, 42 px, the right sidebar's
 * tab bar) less the band's top inset (`inset-panel`), so 34 px, and both
 * sidebars' filter boxes align (the operator, 2026-11-24; LSB-45, LSB-52).
 */
export const TOP_ROW_HEIGHT = 'h-[calc(var(--spacing-sidebar-header)-var(--spacing-inset-panel))]';

/**
 * Every cell is an equal share of the strip (`flex: 1 1 0`), whatever its
 * content; the values' compact forms keep each within its share, so nothing
 * truncates (Fleet-Summary.md § The top row → Widths; `StripFits` checks it).
 */
const TILE =
  'flex min-w-0 flex-1 basis-0 flex-col justify-center gap-[3px] rounded-lg bg-surface-inset px-[3px] text-left transition-colors hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active';
/** The one tile of a strip whose activity stream is unavailable. */
const UNAVAILABLE_TILE =
  'flex min-w-0 flex-1 items-center gap-1.5 rounded-lg bg-surface-inset px-2 text-left text-[11px] text-secondary transition-colors hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active';
/** The cpu tile shows from a 250 px row. */
const CPU_TILE = `${TILE} hidden @min-[250px]/pulse:flex`;
/** A graphic fills its cell's width without adding to it: the text sets the width. */
const GRAPHIC_SLOT = 'relative block h-[10px]';
const SPARK = 'absolute inset-0 block h-full w-full';

/** The burn glyph: the position against the target in a shape, not a colour. */
export function burnGlyph(position: BurnView['position']): string {
  switch (position) {
    case 'above':
      return '▲';
    case 'below':
      return '▼';
    case 'on':
      return '●';
    case 'stalled':
      return '!';
    case 'idle':
      return '○';
    case 'untargeted':
      return '';
  }
}

/**
 * The response stat's mark: a reply arrow for the median answer time, an
 * hourglass for the longest wait now (font glyphs render unevenly at 10 px).
 */
export function ResponseIcon(props: { kind: 'median' | 'oldest' }): JSX.Element {
  return (
    <svg
      class="mr-0.5 inline-block h-2.5 w-2.5 align-[-1px]"
      viewBox="0 0 10 10"
      fill="none"
      stroke="currentColor"
      stroke-width="1.3"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
      data-icon={props.kind === 'median' ? 'reply' : 'hourglass'}
    >
      {props.kind === 'median' ? (
        <path d="M4 2 1.5 4.5 4 7M1.8 4.5H6a2.5 2.5 0 0 1 2.5 2.5v1" />
      ) : (
        <path d="M2.5 1.5h5M2.5 8.5h5M3 1.5c0 2 4 2 4 3.5S3 6.5 3 8.5M7 1.5c0 2-4 2-4 3.5s4 1.5 4 3.5" />
      )}
    </svg>
  );
}

function Skeleton(): JSX.Element {
  return (
    <>
      <span
        class="h-2.5 w-8 max-w-full rounded-sm bg-surface-skeleton motion-safe:animate-pulse"
        aria-hidden="true"
      />
      <span
        class="h-[6px] w-full rounded-sm bg-surface-skeleton motion-safe:animate-pulse"
        aria-hidden="true"
      />
    </>
  );
}

export function FleetPulseStrip(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const state = () => {
    if (vm.latest()) return 'live';
    return vm.activityState() === 'unavailable' ? 'unavailable' : 'loading';
  };
  /** A tile's button: opens the dialog on `view`, the row's click handler aside. */
  const opens = (view: DialogView) => ({
    type: 'button' as const,
    'aria-haspopup': 'dialog' as const,
    'aria-expanded': vm.isOpen(),
    onClick: (e: MouseEvent) => {
      e.stopPropagation();
      vm.open(view);
    },
  });
  return (
    // The row of tiles: a group named with every glance value. A click in a
    // gap between the tiles opens the overview (a pointer convenience; each
    // tile is the keyboard's way in).
    <div
      role="group"
      class={`flex ${TOP_ROW_HEIGHT} min-w-0 flex-1 cursor-pointer items-stretch gap-pulse`}
      aria-label={vm.stripLabel()}
      title={vm.header()}
      onClick={() => vm.open()}
      data-testid="fleet-pulse-strip"
      data-state={state()}
      data-stream={vm.activityState()}
    >
      <Switch>
        <Match when={state() === 'loading'}>
          <button {...opens('operator')} class={TILE} aria-label="Sessions loading">
            <Skeleton />
          </button>
          <button {...opens('inference')} class={TILE} aria-label="Token burn loading">
            <Skeleton />
          </button>
          <button {...opens('compute')} class={CPU_TILE} aria-label="Fleet CPU loading">
            <Skeleton />
          </button>
        </Match>
        <Match when={state() === 'unavailable'}>
          <button
            {...opens('overview')}
            class={UNAVAILABLE_TILE}
            aria-label="Fleet activity unavailable. Show the fleet summary"
            data-testid="fleet-pulse-unavailable"
          >
            <svg
              class="h-3.5 w-3.5 flex-none text-muted"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              stroke-width="1.5"
              aria-hidden="true"
            >
              <path
                d="M1 9h3l2-5 3 9 2-6 1 2h3"
                stroke-dasharray="2 1.5"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
            <span class="whitespace-nowrap @max-[249px]/pulse:hidden">
              Fleet activity unavailable
            </span>
            <span class="whitespace-nowrap @min-[250px]/pulse:hidden">Unavailable</span>
          </button>
        </Match>
        <Match when={state() === 'live'}>
          <button
            {...opens('operator')}
            class={TILE}
            data-cell="sessions"
            aria-label={`${vm.latest()!.activeAgents} working sessions${
              vm.waitingOnYou() !== null ? `, ${vm.waitingOnYou()} waiting for your input` : ''
            }${vm.responseStat() ? `, ${vm.responseStat()!.detail}` : ''}. Show the operator details`}
          >
            <span class="flex items-baseline gap-0.5 whitespace-nowrap leading-[13px]">
              <span
                class="text-xs font-semibold tabular-nums text-heading"
                title="Working sessions"
              >
                {vm.latest()!.activeAgents}
              </span>
              <Show when={vm.responseStat()}>
                {stat => (
                  <span
                    class="ml-auto hidden whitespace-nowrap pl-0.5 text-[10px] tabular-nums text-secondary @min-[250px]/pulse:inline"
                    data-testid="fleet-pulse-response"
                    data-kind={stat().kind}
                  >
                    <ResponseIcon kind={stat().kind} />
                    {stat().text}
                  </span>
                )}
              </Show>
            </span>
            <span class={GRAPHIC_SLOT}>
              <Sparkline
                class={`${SPARK} text-brand-primary`}
                points={vm.sessionsSeries()}
                extra={[
                  {
                    points: vm.waitingSeries(),
                    class: 'text-status-waiting',
                    dashed: true,
                    testId: 'fleet-pulse-waiting-line',
                  },
                ]}
                span={vm.span()}
                step
                fit
                label={`Working sessions over the last hour, now ${vm.latest()!.activeAgents}${
                  vm.waitingOnYou() !== null
                    ? `; waiting for your input, dashed, now ${vm.waitingOnYou()}`
                    : ''
                }`}
                testId="fleet-pulse-sessions-spark"
              />
            </span>
          </button>
          <button
            {...opens('inference')}
            class={TILE}
            data-cell="burn"
            data-position={vm.burn()?.position}
            aria-label={`Token burn ${vm.burn()?.rateText ?? '0'} tokens per second${
              vm.burn()?.detail ? `, ${vm.burn()!.detail}` : ''
            }. Show the inference details`}
          >
            <span class="flex items-baseline gap-0.5 whitespace-nowrap leading-[13px]">
              <Show when={vm.burn() && burnGlyph(vm.burn()!.position)}>
                <span
                  class={`text-[9px] ${STATUS_TEXT_CLASS[vm.burn()!.tone]}`}
                  aria-hidden="true"
                  data-testid="fleet-pulse-burn-glyph"
                >
                  {burnGlyph(vm.burn()!.position)}
                </span>
              </Show>
              <span class="text-xs font-semibold tabular-nums text-heading">
                {vm.burn()?.rateText}
              </span>
              {/* The unit in full where the row has room, else "/s". */}
              <span class="text-[10px] text-secondary @min-[420px]/pulse:hidden">/s</span>
              <span class="hidden text-[10px] text-secondary @min-[420px]/pulse:inline">tok/s</span>
            </span>
            <span class={GRAPHIC_SLOT}>
              <Sparkline
                class={`${SPARK} text-brand-primary`}
                points={vm.burnSeries()}
                span={vm.span()}
                reference={vm.burn()?.target ?? null}
                label={`Token burn over the last hour, now ${vm.burn()?.rateText ?? '0'} tokens per second, ${vm.burn()?.detail ?? ''}; the target is the thin line`}
                testId="fleet-pulse-burn-spark"
              />
            </span>
          </button>
          <button
            {...opens('compute')}
            class={CPU_TILE}
            data-cell="cpu"
            aria-label={`${cpuStatusWords(vm)}; ${vm.cpuWords()}. Show the compute details`}
          >
            <CpuTileBody vm={vm} />
          </button>
        </Match>
      </Switch>
    </div>
  );
}

/** The executors in words: "6 executors, all online", "5 of 6 executors online, 1 offline". */
export function cpuStatusWords(vm: FleetPulseVM): string {
  const n = vm.executorCounts();
  if (!n) return 'Executors not reported';
  if (n.online === n.total) return `${n.total} executor${n.total === 1 ? '' : 's'}, all online`;
  return `${n.online} of ${n.total} executors online, ${n.total - n.online} offline`;
}

/** The dashed circle of an offline executor (offline is dotted everywhere in the summary). */
function OfflineIcon(): JSX.Element {
  return (
    <svg
      class="mr-px inline-block h-2 w-2 align-[-0.5px]"
      viewBox="0 0 8 8"
      fill="none"
      stroke="currentColor"
      stroke-width="1.3"
      stroke-dasharray="1.6 1.2"
      aria-hidden="true"
    >
      <circle cx="4" cy="4" r="3.1" />
    </svg>
  );
}

/**
 * The cpu tile's content (Fleet-Summary.md § The top row → cpu): the average
 * load at the left, the executors' status at the right (a green count when
 * all are online, else the offline count in red after a dashed circle),
 * over the last hour's average, highest and lowest loads against the ideal.
 */
export function CpuTileBody(props: {
  vm: FleetPulseVM;
  /**
   * The alternatives the temporary comparison story shows (lines are
   * chosen: the operator's three lines, and a band floods the 10 px slot
   * when the spread is wide; the red count is chosen: "M/N" overflows the
   * tile from a few hundred executors). Removed with that story.
   */
  spread?: 'lines' | 'band';
  status?: 'offline' | 'ratio';
}): JSX.Element {
  const vm = props.vm;
  const counts = () => vm.executorCounts();
  const mean = () => vm.cpuNow()?.mean ?? null;
  return (
    <>
      <span class="flex items-baseline gap-0.5 whitespace-nowrap leading-[13px]">
        <Show
          when={mean() !== null}
          fallback={
            <span class="text-[11px] text-secondary" data-testid="fleet-pulse-cpu-none">
              CPU <span class="text-muted">–</span>
            </span>
          }
        >
          <span
            class="text-xs font-semibold tabular-nums text-heading"
            data-testid="fleet-pulse-cpu-mean"
          >
            {fmtLoad(mean()!)}
          </span>
        </Show>
        <Show when={counts()}>
          {n => (
            <span
              class="ml-auto flex-none text-[10px] font-semibold tabular-nums"
              data-testid="fleet-pulse-executors"
              title={cpuStatusWords(vm)}
              data-status={n().online === n().total ? 'all-online' : 'offline'}
            >
              <Show
                when={n().online !== n().total}
                fallback={<span class="text-status-success-text">{n().total}</span>}
              >
                <Show
                  when={(props.status ?? 'offline') === 'offline'}
                  fallback={
                    <span class="font-normal text-secondary">
                      {n().online}/{n().total}
                    </span>
                  }
                >
                  <span class="text-status-error-text">
                    <OfflineIcon />
                    {n().total - n().online}
                  </span>
                </Show>
              </Show>
            </span>
          )}
        </Show>
      </span>
      <span class={GRAPHIC_SLOT}>
        <CpuLoadChart
          class={`${SPARK} text-brand-primary`}
          stats={vm.cpuStats()}
          span={vm.span()}
          maxGapMs={vm.cpuMaxGapMs}
          spread={props.spread ?? 'lines'}
          label={`Fleet CPU load over the last hour: ${vm.cpuWords()}; the ideal is the thin line`}
          testId="fleet-pulse-cpu-chart"
        />
      </span>
    </>
  );
}

/**
 * The + New button: the sidebar's primary action at the row's right (LSB-2's
 * boundary and label contrast, LSB-3's selected state). Its accessible name
 * is "New Conversation", which contains the visible word (WCAG 2.5.3).
 */
export function NewConversationButton(props: {
  onClick: () => void;
  selected: boolean;
  /** Alone in the row (no fleet pulse): it fills the row. */
  wide?: boolean;
}): JSX.Element {
  return (
    <button
      type="button"
      onClick={() => props.onClick()}
      aria-current={props.selected ? 'page' : undefined}
      aria-label="New Conversation"
      title="New Conversation"
      data-testid="sidebar-new-conversation"
      class={`flex ${TOP_ROW_HEIGHT} ${props.wide ? 'flex-1' : 'flex-none'} items-center justify-center gap-1 rounded-lg border px-2.5 text-xs font-medium text-primary transition-colors hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active ${
        props.selected ? 'border-brand bg-brand/10' : 'border-bdr-interactive bg-transparent'
      }`}
    >
      <svg
        class="h-3.5 w-3.5 text-brand"
        fill="none"
        stroke="currentColor"
        viewBox="0 0 24 24"
        aria-hidden="true"
      >
        <path
          stroke-linecap="round"
          stroke-linejoin="round"
          stroke-width="2.25"
          d="M12 4v16m8-8H4"
        />
      </svg>
      New
    </button>
  );
}
