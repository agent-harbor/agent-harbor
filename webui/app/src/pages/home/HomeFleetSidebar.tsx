/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The live Fleet State Dashboard shown in the right sidebar on the
 * new-conversation page (specs/WebUI-PRD.md § Home: the Conversation Page).
 * Displays only live, moment-to-moment operational state — active/waiting/queued
 * sessions, live throughput and fleet balance, connected machines/executors,
 * subscription account-pool headroom, and active remedies when offered.
 * Renders solely from its ViewModel (WTA-AREQ3).
 */

import { For, Match, Show, Switch, type JSX } from 'solid-js';

import { CpuLoadChart } from '@agent-harbor/webui-shared/components/charts/CpuLoadChart';
import { Sparkline } from '@agent-harbor/webui-shared/components/charts/Sparkline';
import { STATUS_TEXT_CLASS } from '@agent-harbor/webui-shared/components/common/status-tone';
import { formatRate } from '@agent-harbor/webui-shared/lib/fleet-summary/burn-grade';
import { fmtLoad } from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-series';
import { format, t, tn } from '@agent-harbor/webui-shared/l10n';

import { burnGlyph } from '../../components/fleet-pulse/FleetPulseStrip';
import { SIDEBAR_HEADING } from '../../components/sidebar/sidebar-heading';
import type { FleetAccountRow, FleetMachineRow, HomeFleetSidebarVM } from './home-fleet-sidebar-vm';

function machineDotClass(row: FleetMachineRow): string {
  if (row.state === 'offline') return 'bg-status-neutral';
  if (row.state === 'connecting') return 'bg-status-waiting';
  if (row.overloaded) return 'bg-status-error';
  if (row.load !== null && row.load > 0.75) return 'bg-status-warning';
  return 'bg-status-success';
}

function machineLoadTextClass(row: FleetMachineRow): string {
  if (row.overloaded) return 'text-status-error-text';
  if (row.load !== null && row.load > 0.75) return 'text-status-warning-text';
  return 'text-secondary';
}

function machineLoadBarClass(row: FleetMachineRow): string {
  if (row.overloaded) return 'bg-status-error';
  if (row.load !== null && row.load > 0.75) return 'bg-status-warning';
  return 'bg-status-active';
}

function accountBarClass(status: FleetAccountRow['status']): string {
  switch (status) {
    case 'usable':
      return 'bg-status-success';
    case 'warning':
      return 'bg-status-warning';
    case 'limited':
    case 'needs-sign-in':
      return 'bg-status-error';
    case 'no-limits':
      return 'bg-status-neutral';
  }
}

function accountTextClass(status: FleetAccountRow['status']): string {
  switch (status) {
    case 'usable':
      return 'text-status-success-text';
    case 'warning':
      return 'text-status-warning-text';
    case 'limited':
    case 'needs-sign-in':
      return 'text-status-error-text';
    case 'no-limits':
      return 'text-muted';
  }
}

function MachineRow(props: { row: FleetMachineRow }): JSX.Element {
  const loadPct = () => (props.row.load !== null ? Math.round(props.row.load * 100) : null);
  const barWidth = () => (loadPct() !== null ? `${Math.max(4, Math.min(100, loadPct()!))}%` : '0%');
  return (
    <li
      class="flex flex-col gap-1 rounded-md px-2 py-1.5 transition-colors hover:bg-surface-hover"
      data-testid="fleet-machine-row"
      data-machine={props.row.name}
      data-state={props.row.state}
    >
      <div class="flex min-w-0 items-center gap-2 text-xs">
        <span
          class={`h-2 w-2 flex-none rounded-full ${machineDotClass(props.row)}`}
          aria-hidden="true"
        />
        <span
          class={`min-w-0 flex-1 truncate font-mono ${
            props.row.state === 'offline' ? 'text-muted' : 'text-primary'
          }`}
          title={props.row.url ? `${props.row.name} (${props.row.url})` : props.row.name}
        >
          {props.row.name}
        </span>
        <Show when={props.row.state === 'online'}>
          <Show when={props.row.activeAgents !== null}>
            <span
              class="flex-none text-[11px] tabular-nums text-secondary"
              data-testid="fleet-machine-active"
            >
              {(() => {
                const count = props.row.activeAgents!;
                return format(tn('{$count} active', '{$count} active', { count }));
              })()}
            </span>
          </Show>
          <Show when={props.row.tokensPerSec !== null && props.row.tokensPerSec! > 0}>
            <span class="flex-none font-mono text-[11px] tabular-nums text-muted">
              {(() => {
                const rate = formatRate(props.row.tokensPerSec!);
                return format(
                  t({
                    comment: '{$rate} is a compact rate such as 1.2k; /s means tokens per second',
                  })`${rate}/s`,
                );
              })()}
            </span>
          </Show>
          <Show when={loadPct() !== null}>
            <span
              class={`flex-none font-mono text-[11px] font-medium tabular-nums ${machineLoadTextClass(props.row)}`}
              data-testid="fleet-machine-load"
            >
              {loadPct()}%
            </span>
          </Show>
        </Show>
        <Show when={props.row.state === 'connecting'}>
          <span class="flex-none text-[11px] text-status-waiting-text">
            {format(t`Connecting`)}
          </span>
        </Show>
        <Show when={props.row.state === 'offline'}>
          <span class="flex-none text-[11px] text-muted">{format(t`Offline`)}</span>
        </Show>
      </div>
      <Show when={props.row.state === 'online' && loadPct() !== null}>
        <div class="ms-4 h-1 overflow-hidden rounded-full bg-surface-inset" aria-hidden="true">
          <div
            class={`h-full rounded-full transition-all duration-base ${machineLoadBarClass(props.row)}`}
            style={{ width: barWidth() }}
          />
        </div>
      </Show>
    </li>
  );
}

function AccountRow(props: { row: FleetAccountRow }): JSX.Element {
  const statusText = () => {
    const r = props.row;
    if (r.status === 'needs-sign-in') return format(t`Sign in required`);
    if (r.status === 'no-limits') return format(t`No limits`);
    if (r.status === 'limited') {
      if (r.resetLabel) {
        const duration = r.resetLabel;
        return format(
          t({ comment: '{$duration} is a short duration such as 12m' })`Limited · ${duration}`,
        );
      }
      return format(t`At limit`);
    }
    if (r.headroomPercent !== null) {
      const percent = r.headroomPercent;
      if (r.windowLabel) {
        const win = r.windowLabel;
        return format(
          t({
            comment: '{$percent} is remaining quota %, {$win} is a short window like 5h or 7d',
          })`${percent}% left · ${win}`,
        );
      }
      return format(t({ comment: '{$percent} is remaining quota %' })`${percent}% left`);
    }
    return format(t`Available`);
  };

  const barWidth = () => {
    if (props.row.status === 'limited' || props.row.status === 'needs-sign-in') return '0%';
    if (props.row.headroomPercent === null) return '100%';
    return `${Math.max(4, Math.min(100, props.row.headroomPercent))}%`;
  };

  return (
    <li
      class="flex flex-col gap-1 rounded-md px-2 py-1.5 transition-colors hover:bg-surface-hover"
      data-testid="fleet-account-row"
      data-account={props.row.id}
      data-status={props.row.status}
    >
      <div class="flex min-w-0 items-center gap-1.5 text-xs">
        <span class="min-w-0 flex-1 truncate font-mono text-primary" title={props.row.id}>
          {props.row.name}
        </span>
        <span class="flex-none rounded bg-surface-inset px-1 py-0.5 text-[10px] text-muted">
          {props.row.agent}
        </span>
        <span
          class={`flex-none text-[11px] font-medium tabular-nums ${accountTextClass(props.row.status)}`}
          data-testid="fleet-account-headroom"
        >
          {statusText()}
        </span>
      </div>
      <Show when={props.row.headroomPercent !== null || props.row.status === 'limited'}>
        <div class="h-1 overflow-hidden rounded-full bg-surface-inset" aria-hidden="true">
          <div
            class={`h-full rounded-full transition-all duration-base ${accountBarClass(props.row.status)}`}
            style={{ width: barWidth() }}
          />
        </div>
      </Show>
    </li>
  );
}

function RowsSkeleton(): JSX.Element {
  return (
    <div class="space-y-2 px-2 py-1" aria-label={format(t`Loading`)}>
      <For each={['w-3/4', 'w-2/3', 'w-1/2']}>
        {width => (
          <div class="flex items-center gap-2 motion-safe:animate-pulse">
            <span class="h-2 w-2 flex-none rounded-full bg-surface-skeleton" />
            <span class={`h-3 rounded bg-surface-skeleton ${width}`} />
          </div>
        )}
      </For>
    </div>
  );
}

export function HomeFleetSidebar(props: { vm: HomeFleetSidebarVM }): JSX.Element {
  const vm = props.vm;

  const statusDot = () => {
    const state = vm.activityState();
    const counts = vm.machineCounts();
    if (state === 'disconnected') return 'bg-status-warning';
    if (counts && counts.total > 0 && counts.online === 0) return 'bg-status-error';
    if (state === 'live' || (counts && counts.online > 0)) return 'bg-status-success';
    return 'bg-status-neutral';
  };

  return (
    <aside
      class="@container flex h-full min-h-0 flex-col overflow-hidden"
      aria-label={format(t`Fleet`)}
      data-testid="home-fleet-sidebar"
    >
      {/* Header band aligned with the left sidebar top row and ChangesTabBar (--spacing-sidebar-header). */}
      <header class="flex h-sidebar-header flex-none items-center gap-2 border-b border-bdr px-3">
        <span class={`h-2 w-2 flex-none rounded-full ${statusDot()}`} aria-hidden="true" />
        <h2 class="text-xs font-semibold text-heading">{format(t`Fleet`)}</h2>
        <Show when={vm.balanceWord()}>
          {word => (
            <span
              class="rounded bg-surface-inset px-1.5 py-0.5 text-[11px] font-medium text-secondary"
              data-testid="fleet-sidebar-balance"
            >
              {word()}
            </span>
          )}
        </Show>
        <Show when={vm.pulse}>
          <button
            type="button"
            class="ms-auto rounded px-1.5 py-0.5 text-[11px] text-secondary transition-colors hover:bg-surface-hover hover:text-heading focus-ring"
            data-testid="fleet-sidebar-open-overview"
            onClick={() => vm.openFleetDialog()}
          >
            {format(t`Overview`)}
          </button>
        </Show>
      </header>

      <div class="min-h-0 flex-1 overflow-y-auto">
        <div class="divide-y divide-bdr-subtle @min-[600px]:grid @min-[600px]:grid-cols-2 @min-[600px]:divide-y-0">
          {/* Live Activity & Throughput */}
          <section
            class="space-y-2.5 p-3 @min-[600px]:col-span-2 @min-[600px]:border-b @min-[600px]:border-bdr-subtle"
            aria-label={format(t`Live activity`)}
            data-testid="fleet-sidebar-activity"
          >
            <div class="grid grid-cols-3 gap-1.5">
              <div
                class="flex flex-col rounded-lg bg-surface-inset px-2.5 py-2"
                data-testid="fleet-metric-working"
              >
                <span class="text-[11px] text-secondary">{format(t`Working`)}</span>
                <span
                  class={`mt-0.5 text-base font-semibold tabular-nums ${
                    vm.workingCount() > 0 ? 'text-status-active-text' : 'text-heading'
                  }`}
                >
                  {vm.workingCount()}
                </span>
              </div>
              <div
                class="flex flex-col rounded-lg bg-surface-inset px-2.5 py-2"
                data-testid="fleet-metric-waiting"
              >
                <span class="text-[11px] text-secondary">{format(t`Waiting`)}</span>
                <span
                  class={`mt-0.5 text-base font-semibold tabular-nums ${
                    vm.waitingCount() > 0 ? 'text-status-waiting-text' : 'text-heading'
                  }`}
                >
                  {vm.waitingCount()}
                </span>
              </div>
              <div
                class="flex flex-col rounded-lg bg-surface-inset px-2.5 py-2"
                data-testid="fleet-metric-queued"
              >
                <span class="text-[11px] text-secondary">{format(t`Queued`)}</span>
                <span
                  class={`mt-0.5 text-base font-semibold tabular-nums ${
                    vm.queuedCount() > 0 ? 'text-status-queued-text' : 'text-heading'
                  }`}
                >
                  {vm.queuedCount()}
                </span>
              </div>
            </div>

            <Show when={vm.burn()}>
              {burn => (
                <div
                  class="rounded-lg bg-surface-inset px-2.5 py-2"
                  data-testid="fleet-sidebar-throughput"
                >
                  <div class="flex items-baseline justify-between gap-2">
                    <span class="flex items-baseline gap-1 text-xs">
                      <Show when={burnGlyph(burn().position)}>
                        <span
                          class={`text-[10px] ${STATUS_TEXT_CLASS[burn().tone]}`}
                          aria-hidden="true"
                        >
                          {burnGlyph(burn().position)}
                        </span>
                      </Show>
                      <span class="font-mono font-semibold tabular-nums text-heading">
                        {burn().rateText}
                      </span>
                      <span class="text-[11px] text-secondary">{format(t`tok/s`)}</span>
                    </span>
                    <span class="truncate text-[11px] tabular-nums text-secondary">
                      {burn().detail}
                    </span>
                  </div>
                  <Show when={vm.burnSeries().length > 1}>
                    <div class="mt-1.5 h-7 overflow-hidden">
                      <Sparkline
                        class="block h-full w-full text-brand-primary"
                        points={vm.burnSeries()}
                        span={vm.span()}
                        reference={burn().target || null}
                        referenceDashed
                        area
                        label={(() => {
                          const rate = burn().rateText;
                          return format(
                            t({
                              comment: '{$rate} is a compact rate such as 3.4k',
                            })`Token throughput over the last hour, now ${rate} tokens per second`,
                          );
                        })()}
                        testId="fleet-sidebar-burn-spark"
                      />
                    </div>
                  </Show>
                </div>
              )}
            </Show>

            <Show when={vm.responseStat()}>
              {stat => (
                <p
                  class="text-[11px] text-secondary first-letter:uppercase"
                  data-testid="fleet-sidebar-response"
                >
                  {stat().detail}
                </p>
              )}
            </Show>

            <Show when={vm.headline()}>
              {headline => (
                <p class="text-xs text-primary" data-testid="fleet-sidebar-headline">
                  {headline()}
                </p>
              )}
            </Show>

            <Show when={vm.remedies().length > 0}>
              <div class="space-y-1 pt-0.5" data-testid="fleet-sidebar-remedies">
                <For each={vm.remedies().slice(0, 3)}>
                  {remedy => (
                    <button
                      type="button"
                      class="flex w-full items-center gap-1.5 rounded-md border border-bdr-subtle bg-surface-overlay px-2 py-1.5 text-start text-[11px] text-primary transition-colors hover:bg-surface-hover focus-ring"
                      data-testid="fleet-sidebar-remedy"
                      onClick={() => vm.runRemedy(remedy)}
                    >
                      <span class="min-w-0 flex-1 truncate">{remedy.summary}</span>
                      <span class="flex-none text-muted" aria-hidden="true">
                        →
                      </span>
                    </button>
                  )}
                </For>
              </div>
            </Show>
          </section>

          {/* Connected Machines / Executors */}
          <section
            class="space-y-2 p-3 @min-[600px]:border-e @min-[600px]:border-bdr-subtle"
            aria-label={format(t`Machines`)}
            data-testid="fleet-sidebar-machines"
          >
            <div class="flex items-center justify-between gap-2">
              <h3 class={SIDEBAR_HEADING}>{format(t`Machines`)}</h3>
              <div class="flex items-center gap-2 text-[11px] tabular-nums text-secondary">
                <Show when={vm.cpuNow()?.mean !== null && vm.cpuNow()?.mean !== undefined}>
                  <span data-testid="fleet-sidebar-cpu-avg">
                    {(() => {
                      const avg = fmtLoad(vm.cpuNow()!.mean!);
                      return format(
                        t({ comment: '{$avg} is an average CPU load percentage' })`${avg} avg`,
                      );
                    })()}
                  </span>
                </Show>
                <Show when={vm.machineCounts()}>
                  {counts => (
                    <span
                      class={
                        counts().online < counts().total
                          ? 'font-medium text-status-warning-text'
                          : 'text-secondary'
                      }
                      data-testid="fleet-sidebar-machine-counts"
                    >
                      {(() => {
                        const online = counts().online;
                        const total = counts().total;
                        return format(
                          t({
                            comment: '{$online} of {$total} fleet machines currently online',
                          })`${online}/${total} online`,
                        );
                      })()}
                    </span>
                  )}
                </Show>
              </div>
            </div>

            <Show when={vm.cpuStats().length > 1}>
              <div class="h-10 overflow-hidden rounded-lg bg-surface-inset px-2 py-1.5">
                <CpuLoadChart
                  class="block h-full w-full"
                  stats={vm.cpuStats()}
                  span={vm.span()}
                  target={vm.cpuTarget}
                  maxGapMs={vm.cpuMaxGapMs}
                  label={format(t`Fleet CPU load over the last hour`)}
                  testId="fleet-sidebar-cpu-chart"
                />
              </div>
            </Show>

            <Switch>
              <Match when={vm.machinesLoading()}>
                <RowsSkeleton />
              </Match>
              <Match when={vm.machines().length > 0}>
                <ul class="space-y-0.5">
                  <For each={vm.machines()}>{row => <MachineRow row={row} />}</For>
                </ul>
              </Match>
              <Match when={vm.serversError()}>
                {err => (
                  <p class="px-1 text-xs text-status-error-text" role="alert">
                    {err()}
                  </p>
                )}
              </Match>
              <Match when={true}>
                <p class="px-1 text-xs text-muted" data-testid="fleet-sidebar-machines-empty">
                  {format(t`No connected machines reported.`)}
                </p>
              </Match>
            </Switch>
          </section>

          {/* Subscription / Account Pool Headroom */}
          <section
            class="space-y-2 p-3"
            aria-label={format(t`Accounts`)}
            data-testid="fleet-sidebar-accounts"
          >
            <div class="flex items-center justify-between gap-2">
              <h3 class={SIDEBAR_HEADING}>{format(t`Accounts`)}</h3>
              <div class="flex items-center gap-2">
                <Show when={vm.accountSummary()}>
                  {summary => (
                    <span
                      class="text-[11px] tabular-nums text-secondary"
                      data-testid="fleet-sidebar-account-summary"
                    >
                      {(() => {
                        const usable = summary().usable;
                        const total = summary().total;
                        return format(
                          t({
                            comment: '{$usable} of {$total} subscription accounts currently usable',
                          })`${usable}/${total} usable`,
                        );
                      })()}
                    </span>
                  )}
                </Show>
                <button
                  type="button"
                  class="rounded px-1.5 py-0.5 text-[11px] text-secondary transition-colors hover:bg-surface-hover hover:text-heading focus-ring"
                  data-testid="fleet-sidebar-accounts-link"
                  onClick={() => vm.openAccountLimits()}
                >
                  {format(t`Limits`)}
                </button>
              </div>
            </div>

            <Switch>
              <Match when={vm.accountsState() === 'loading'}>
                <RowsSkeleton />
              </Match>
              <Match when={vm.accounts().length > 0}>
                <ul class="space-y-0.5">
                  <For each={vm.accounts()}>{row => <AccountRow row={row} />}</For>
                </ul>
              </Match>
              <Match when={vm.accountSummary()}>
                {summary => (
                  <p
                    class="px-1 text-xs text-secondary"
                    data-testid="fleet-sidebar-accounts-fallback"
                  >
                    {(() => {
                      const usable = summary().usable;
                      const atLimit = summary().atLimit;
                      return format(
                        t({
                          comment: 'Summary when per-account breakdown is not loaded',
                        })`${usable} usable · ${atLimit} at limit`,
                      );
                    })()}
                  </p>
                )}
              </Match>
              <Match when={vm.accountsState() === 'error' && vm.accountsError()}>
                <p class="px-1 text-xs text-status-error-text" role="alert">
                  {vm.accountsError()}
                </p>
              </Match>
              <Match when={vm.accountsState() === 'unavailable'}>
                <p class="px-1 text-xs text-muted" data-testid="fleet-sidebar-accounts-unavailable">
                  {format(t`Account limits are not reported on this server.`)}
                </p>
              </Match>
              <Match when={true}>
                <p class="px-1 text-xs text-muted" data-testid="fleet-sidebar-accounts-empty">
                  {format(t`No accounts configured.`)}
                </p>
              </Match>
            </Switch>
          </section>
        </div>
      </div>
    </aside>
  );
}
