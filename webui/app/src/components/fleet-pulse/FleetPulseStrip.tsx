/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet pulse strip: the WebUI's glance presentation of the fleet
 * summary (specs/Fleet-Balance/Fleet-Summary.md § WebUI presentation → The
 * strip), at the left of the sidebar's top row, the + New button at its
 * right. One button that opens the fleet dialog; inside it, cells of a value
 * over a word-sized time series of the last hour:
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
 * - **cpu**: "N/M" executors (the executor summary) over the fleet CPU
 *   profile, a line like the other two plots: the executors along x, the most
 *   loaded in the centre, each one's demand over the ideal as y, the ideal a
 *   thin reference line, excess above it shaded warning to error, offline
 *   machines a dotted baseline at the ends; from a row width of 250 px.
 *
 * The strip pads its cells by the same `pulse` spacing as its gap to + New.
 * The three cells are equal thirds of the strip at every width (the
 * operator, 2026-11-24), and nothing in them truncates: each value has a
 * compact form that fits a third at the narrowest width that shows it
 * (Fleet-Summary.md § The top row → Widths; the `StripFits` story checks
 * both). The row is the CSS container (`@container/pulse`); it keeps
 * LSB-45's 34 px height, so LSB-52's header alignment holds. Renders only
 * from its ViewModel.
 */

import { Match, Show, Switch, type JSX } from 'solid-js';

import { CpuProfile } from '@agent-harbor/webui-shared/components/charts/CpuProfile';
import { Sparkline } from '@agent-harbor/webui-shared/components/charts/Sparkline';
import { STATUS_TEXT_CLASS } from '@agent-harbor/webui-shared/components/common/status-tone';

import type { BurnView, FleetPulseVM } from './fleet-pulse-vm';

/**
 * Every cell is an equal share of the strip (`flex: 1 1 0`), whatever its
 * content; the values' compact forms keep each within its share, so nothing
 * truncates (Fleet-Summary.md § The top row → Widths; `StripFits` checks it).
 */
const CELL = 'flex min-w-0 flex-1 basis-0 flex-col justify-center gap-[3px] px-0.5';
const SEP = 'my-0.5 w-px flex-none bg-bdr-subtle';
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
    <span
      class="flex min-w-0 flex-1 basis-0 flex-col justify-center gap-[3px] px-1"
      aria-hidden="true"
    >
      <span class="h-2.5 w-8 max-w-full rounded-sm bg-surface-skeleton motion-safe:animate-pulse" />
      <span class="h-[6px] w-full rounded-sm bg-surface-skeleton motion-safe:animate-pulse" />
    </span>
  );
}

export function FleetPulseStrip(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const state = () => {
    if (vm.latest()) return 'live';
    return vm.activityState() === 'unavailable' ? 'unavailable' : 'loading';
  };
  return (
    <button
      type="button"
      class="flex h-[34px] min-w-0 flex-1 items-stretch overflow-hidden rounded-lg bg-surface-inset p-pulse text-left transition-colors hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active"
      aria-label={vm.stripLabel()}
      aria-haspopup="dialog"
      aria-expanded={vm.isOpen()}
      title={vm.header()}
      onClick={() => vm.open()}
      data-testid="fleet-pulse-strip"
      data-state={state()}
      data-stream={vm.activityState()}
    >
      <Switch>
        <Match when={state() === 'loading'}>
          <Skeleton />
          <span class={SEP} />
          <Skeleton />
          <span class={`${SEP} hidden @min-[250px]/pulse:block`} />
          <span class="hidden min-w-0 flex-1 @min-[250px]/pulse:flex">
            <Skeleton />
          </span>
        </Match>
        <Match when={state() === 'unavailable'}>
          <span
            class="flex min-w-0 flex-1 items-center gap-1.5 px-2 text-[11px] text-secondary"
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
          </span>
        </Match>
        <Match when={state() === 'live'}>
          <span class={CELL} data-cell="sessions">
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
          </span>
          <span class={SEP} />
          <span class={CELL} data-cell="burn" data-position={vm.burn()?.position}>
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
          </span>
          <span class={`${SEP} hidden @min-[250px]/pulse:block`} />
          <span class={`${CELL} hidden @min-[250px]/pulse:flex`} data-cell="cpu">
            {/* "N/M executors" above the box (the operator, 2026-11-24: it was the top bar's label). */}
            <span
              class="flex items-baseline gap-0.5 whitespace-nowrap leading-[13px]"
              data-testid="fleet-pulse-executors"
            >
              <Show
                when={vm.executorLabel()}
                fallback={
                  <span class="text-[11px] text-secondary">
                    CPU <span class="text-muted">–</span>
                  </span>
                }
              >
                {/* "5/6", and "5/6 executors" where a third has room (from a 560 px
                    row); the full words are always in the name. */}
                <span class="text-[10px] tabular-nums text-secondary">
                  {vm.executorCounts()
                    ? `${vm.executorCounts()!.online}/${vm.executorCounts()!.total}`
                    : ''}
                  <span class="hidden @min-[560px]/pulse:inline">
                    {vm.executorLabel()?.replace(/^\d+\/\d+/, '')}
                  </span>
                </span>
              </Show>
              <Show when={vm.cpu()}>
                {c => (
                  <>
                    <span class="ml-auto hidden flex-none text-[10px] font-semibold tabular-nums text-heading @min-[420px]/pulse:inline">
                      {Math.round(c().meanUtil * 100)}%
                    </span>
                    {/* The overload badge: "▲" alone in a narrow row, "▲37" from 320 px. */}
                    <Show when={c().overloaded > 0}>
                      <span
                        class="ml-auto flex-none text-[10px] font-semibold tabular-nums text-status-error-text @min-[420px]/pulse:ml-0"
                        data-testid="fleet-pulse-overloaded"
                      >
                        ▲<span class="hidden @min-[320px]/pulse:inline">{c().overloaded}</span>
                      </span>
                    </Show>
                  </>
                )}
              </Show>
            </span>
            <span class={GRAPHIC_SLOT}>
              <CpuProfile
                class="absolute inset-0"
                executors={(() => {
                  const f = vm.executorCpu();
                  return f.state === 'ready' ? f.value : null;
                })()}
                counts={vm.executorCounts()}
                label={
                  vm.cpu()
                    ? `Fleet CPU profile: ${vm.cpu()!.online} machines sorted by load, ${vm.cpu()!.overloaded} overloaded, ${vm.cpu()!.underused} under-used, ${vm.cpu()!.offline} offline`
                    : 'Fleet CPU not reported'
                }
                testId="fleet-pulse-cpu-profile"
              />
            </span>
          </span>
        </Match>
      </Switch>
    </button>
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
      class={`flex h-[34px] ${props.wide ? 'flex-1' : 'flex-none'} items-center justify-center gap-1 rounded-lg border px-2.5 text-xs font-medium text-primary transition-colors hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active ${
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
