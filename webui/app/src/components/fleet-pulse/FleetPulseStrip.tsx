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
 * - **active**: the active sessions (the tray badge's number), a step line;
 * - **tok/s**: the burn rate, a line with the target dashed, and a glyph
 *   that says below, on or above the target without colour;
 * - **balance**: the binding resource over three tiny bars (the popup's
 *   balance bars), from a row width of 250 px;
 * - **waiting**: work waiting on you (the inbox), from a row width of 420 px.
 *
 * The row is the CSS container (`@container/pulse`), so the cells follow the
 * sidebar's width; it keeps LSB-45's 34 px height, so LSB-52's header
 * alignment holds. Renders only from its ViewModel.
 */

import { Match, Show, Switch, type JSX } from 'solid-js';

import { Sparkline } from '@agent-harbor/webui-shared/components/charts/Sparkline';
import { STATUS_TEXT_CLASS } from '@agent-harbor/webui-shared/components/common/status-tone';
import {
  FACTORS,
  fmtSessions,
  type BalancePool,
} from '@agent-harbor/webui-shared/lib/fleet-summary/model';

import type { BurnView, FleetPulseVM } from './fleet-pulse-vm';

const CELL = 'flex min-w-0 flex-1 flex-col justify-center gap-[3px] px-1.5';
const SEP = 'my-1.5 w-px flex-none bg-bdr-subtle';
const SPARK = 'block h-[11px] w-full';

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

/** The three supplies as tiny bars on one scale; the binding one in the brand colour. */
export function MiniBars(props: { pool: BalancePool | undefined }): JSX.Element {
  const max = () => {
    const p = props.pool;
    return p ? Math.max(p.compute, p.inference, p.backlog, 1) : 1;
  };
  return (
    <span class="flex h-[11px] w-full flex-col justify-between" aria-hidden="true">
      {FACTORS.map(f => (
        <span class="relative block h-[3px] w-full rounded-full bg-surface-hover">
          <Show
            when={props.pool}
            fallback={<span class="absolute inset-0 border-t border-dashed border-bdr-subtle" />}
          >
            {p => (
              <span
                class={`absolute inset-y-0 left-0 rounded-full ${
                  p().state.split('+').includes(f) ? 'bg-brand-primary' : 'bg-status-neutral'
                }`}
                style={{ width: `${Math.max(4, (p()[f] / max()) * 100)}%` }}
                data-factor={f}
              />
            )}
          </Show>
        </span>
      ))}
    </span>
  );
}

function Skeleton(): JSX.Element {
  return (
    <span class={CELL} aria-hidden="true">
      <span class="h-2.5 w-8 rounded-sm bg-surface-skeleton motion-safe:animate-pulse" />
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
      class="flex h-[34px] min-w-0 flex-1 items-stretch overflow-hidden rounded-lg border border-transparent bg-surface-inset text-left transition-colors hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active"
      aria-label={vm.stripLabel()}
      aria-haspopup="dialog"
      aria-expanded={vm.isOpen()}
      title={`${vm.header()}${vm.headline() ? ` · ${vm.headline()}` : ''}`}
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
            <span class="truncate">Fleet activity unavailable</span>
          </span>
        </Match>
        <Match when={state() === 'live'}>
          <span class={CELL} data-cell="sessions">
            <span class="flex items-baseline gap-1 leading-[13px]">
              <span class="text-xs font-semibold tabular-nums text-heading">
                {vm.latest()!.activeAgents}
              </span>
              <span class="truncate text-[10px] text-secondary">active</span>
            </span>
            <Sparkline
              class={`${SPARK} text-brand-primary`}
              points={vm.sessionsSeries()}
              span={vm.span()}
              step
              fit
              label={`Active sessions over the last hour, now ${vm.latest()!.activeAgents}`}
              testId="fleet-pulse-sessions-spark"
            />
          </span>
          <span class={SEP} />
          <span class={CELL} data-cell="burn" data-position={vm.burn()?.position}>
            <span class="flex items-baseline gap-1 leading-[13px]">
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
              <span class="text-[10px] text-secondary @min-[320px]/pulse:hidden">/s</span>
              <span class="hidden truncate text-[10px] text-secondary @min-[320px]/pulse:inline">
                tok/s
              </span>
            </span>
            <Sparkline
              class={`${SPARK} text-brand-primary`}
              points={vm.burnSeries()}
              span={vm.span()}
              reference={vm.burn()?.target ?? null}
              label={`Token burn over the last hour, now ${vm.burn()?.rateText ?? '0'} tokens per second, ${vm.burn()?.detail ?? ''}`}
              testId="fleet-pulse-burn-spark"
            />
          </span>
          <span class={`${SEP} hidden @min-[250px]/pulse:block`} />
          <span class={`${CELL} hidden @min-[250px]/pulse:flex`} data-cell="balance">
            <span
              class={`truncate text-[11px] leading-[13px] font-medium ${vm.pool() ? 'text-heading' : 'text-secondary'}`}
            >
              {vm.balanceWord() ?? 'Balance'}
              <Show when={!vm.pool()}>
                <span class="text-muted"> –</span>
              </Show>
            </span>
            <MiniBars pool={vm.pool()} />
          </span>
          <span class={`${SEP} hidden @min-[420px]/pulse:block`} />
          <span class={`${CELL} hidden @min-[420px]/pulse:flex`} data-cell="waiting">
            <span class="flex items-baseline gap-1 leading-[13px]">
              <span class="text-xs font-semibold tabular-nums text-heading">
                {vm.waitingOnYou() === null ? '–' : fmtSessions(vm.waitingOnYou()!)}
              </span>
              <span class="truncate text-[10px] text-secondary">on you</span>
            </span>
            <span class="block h-[11px]" aria-hidden="true" />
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
      class={`flex h-[34px] ${props.wide ? 'flex-1' : 'flex-none'} items-center justify-center gap-1 rounded-lg border px-3 text-xs font-medium text-primary transition-colors hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active ${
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
