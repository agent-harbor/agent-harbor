/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The New Conversation Capacity Dashboard shown in the right sidebar by
 * default on the new-conversation page (specs/Design-System/WebUI/home.md
 * HOME-50).
 *
 * Answers at a glance:
 * - Inference capacity aggregated by provider/account type (`Claude`, `Codex`,
 *   `Gemini`, `OpenCode`) with advisable max concurrent sessions.
 * - Compute capacity & one-click cloud-fit execution target picker across
 *   Your Fleet (Local / On-Prem), Upstream Provider Clouds, and Agent Harbor
 *   Cloud.
 *
 * Renders solely from its ViewModel (WTA-AREQ3).
 */

import { For, Match, Show, Switch, type JSX } from 'solid-js';

import type {
  AccountTypeCapacity,
  CloudFitAssessment,
  CloudFitVerdict,
} from '@agent-harbor/rest-client';
import { Sparkline } from '@agent-harbor/webui-shared/components/charts/Sparkline';
import { STATUS_TEXT_CLASS } from '@agent-harbor/webui-shared/components/common/status-tone';
import { format, t, tn } from '@agent-harbor/webui-shared/l10n';

import { burnGlyph } from '../../components/fleet-pulse/FleetPulseStrip';
import { SIDEBAR_HEADING } from '../../components/sidebar/sidebar-heading';
import {
  formatResetCountdown,
  type FleetMachineRow,
  type HomeFleetSidebarVM,
} from './home-fleet-sidebar-vm';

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

function inferenceBarClass(row: AccountTypeCapacity): string {
  if (row.advisableMaxConcurrent === 0) return 'bg-status-error';
  if (row.avgHeadroomPercent !== undefined && row.avgHeadroomPercent < 25) {
    return 'bg-status-warning';
  }
  return 'bg-status-success';
}

function inferenceConcurrencyTextClass(row: AccountTypeCapacity): string {
  if (row.advisableMaxConcurrent === 0) return 'text-status-error-text';
  if (row.avgHeadroomPercent !== undefined && row.avgHeadroomPercent < 25) {
    return 'text-status-warning-text';
  }
  return 'text-status-success-text';
}

function billingModeLabel(mode: AccountTypeCapacity['billingMode']): string {
  switch (mode) {
    case 'unlimited':
      return format(t`Unlimited / API`);
    case 'mixed':
      return format(t`5h + API`);
    case 'rolling_window':
      return format(t`5h rolling`);
  }
}

function verdictPill(verdict: CloudFitVerdict): { label: string; className: string } {
  switch (verdict) {
    case 'fits':
      return {
        label: format(t`Fits`),
        className: 'bg-status-success-bg text-status-success-text',
      };
    case 'fits_tight':
      return {
        label: format(t`Fits · tight`),
        className: 'bg-status-warning-bg text-status-warning-text',
      };
    case 'does_not_fit':
      return {
        label: format(t`Doesn't fit`),
        className: 'bg-status-error-bg text-status-error-text',
      };
    case 'unknown':
      return {
        label: format(t`Unmeasured`),
        className: 'bg-surface-inset text-secondary',
      };
  }
}

function RadioIndicator(props: { selected: boolean; disabled?: boolean }): JSX.Element {
  return (
    <Show
      when={!props.disabled}
      fallback={
        <svg
          class="mt-0.5 h-3.5 w-3.5 flex-none text-secondary"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.5"
          aria-hidden="true"
        >
          <circle cx="8" cy="8" r="6" />
          <line x1="3.8" y1="12.2" x2="12.2" y2="3.8" />
        </svg>
      }
    >
      <span
        class={`mt-0.5 flex h-3.5 w-3.5 flex-none items-center justify-center rounded-full border transition-colors ${
          props.selected ? 'border-brand bg-brand' : 'border-bdr-interactive bg-surface-input'
        }`}
        aria-hidden="true"
      >
        <Show when={props.selected}>
          <span class="h-1.5 w-1.5 rounded-full bg-white" />
        </Show>
      </span>
    </Show>
  );
}

function InferenceTypeRow(props: { row: AccountTypeCapacity; nowMs: number }): JSX.Element {
  const barWidth = () => {
    const r = props.row;
    if (r.advisableMaxConcurrent === 0 && r.usableAccounts === 0) return '0%';
    const pct = r.avgHeadroomPercent ?? (r.unlimitedAccounts > 0 ? 100 : 0);
    return `${Math.max(4, Math.min(100, Math.round(pct)))}%`;
  };

  const concurrencyLabel = () => {
    const r = props.row;
    if (r.advisableMaxConcurrent > 0) {
      const count = r.advisableMaxConcurrent;
      return format(
        t({
          comment: '{$count} is the estimated max advisable concurrent sessions for this provider',
        })`up to ~${count} concurrent`,
      );
    }
    const reset = formatResetCountdown(r.soonestResetAtMs, props.nowMs);
    if (reset) {
      return format(
        t({ comment: '{$reset} is a short reset countdown like 25m' })`At limit · ${reset}`,
      );
    }
    return format(t`At limit`);
  };

  return (
    <li
      class="flex flex-col gap-0.5 rounded-lg bg-surface-inset px-2 py-1.5"
      data-testid="fleet-inference-type-row"
      data-provider-type={props.row.providerType}
      data-advisable={props.row.advisableMaxConcurrent}
    >
      <div class="flex min-w-0 items-center gap-1.5 text-xs">
        <span class="font-medium text-heading">{props.row.displayName}</span>
        <span class="truncate rounded bg-surface-overlay px-1 py-0.5 text-[11px] text-secondary">
          {billingModeLabel(props.row.billingMode)}
        </span>
      </div>
      <div class="flex items-baseline justify-between gap-1.5 text-[11px] tabular-nums">
        <span
          class={`font-semibold ${inferenceConcurrencyTextClass(props.row)}`}
          data-testid="fleet-inference-concurrency"
        >
          {concurrencyLabel()}
        </span>
        <span class="text-secondary" data-testid="fleet-inference-usable">
          {(() => {
            const usable = props.row.usableAccounts;
            const total = props.row.totalAccounts;
            return format(
              t({
                comment:
                  '{$usable} of {$total} accounts of this provider type are usable right now',
              })`${usable}/${total} usable`,
            );
          })()}
        </span>
      </div>
      <div class="mt-0.5 h-1 overflow-hidden rounded-full bg-surface-overlay" aria-hidden="true">
        <div
          class={`h-full rounded-full transition-all duration-base ${inferenceBarClass(props.row)}`}
          style={{ width: barWidth() }}
        />
      </div>
    </li>
  );
}

function MachineMicroRow(props: { row: FleetMachineRow }): JSX.Element {
  const loadPct = () => (props.row.load !== null ? Math.round(props.row.load * 100) : null);
  return (
    <li
      class="flex min-w-0 items-center gap-1.5 text-[11px]"
      data-testid="fleet-machine-row"
      data-machine={props.row.name}
      data-state={props.row.state}
    >
      <span
        class={`h-1.5 w-1.5 flex-none rounded-full ${machineDotClass(props.row)}`}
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
          <span class="flex-none tabular-nums text-secondary" data-testid="fleet-machine-active">
            {(() => {
              const count = props.row.activeAgents!;
              return format(tn('{$count} active', '{$count} active', { count }));
            })()}
          </span>
        </Show>
        <Show when={loadPct() !== null}>
          <span
            class={`flex-none font-mono font-medium tabular-nums ${machineLoadTextClass(props.row)}`}
            data-testid="fleet-machine-load"
          >
            {loadPct()}%
          </span>
        </Show>
      </Show>
      <Show when={props.row.state === 'connecting'}>
        <span class="flex-none text-status-waiting-text">{format(t`Connecting`)}</span>
      </Show>
      <Show when={props.row.state === 'offline'}>
        <span class="flex-none text-muted">{format(t`Offline`)}</span>
      </Show>
    </li>
  );
}

function CloudTargetButton(props: {
  assessment: CloudFitAssessment;
  selected: boolean;
  onSelect: () => void;
}): JSX.Element {
  const pill = () => verdictPill(props.assessment.verdict);
  const specLine = () => {
    const tgt = props.assessment.target;
    const ram = Number.isInteger(tgt.ramGib) ? `${tgt.ramGib}` : tgt.ramGib.toFixed(1);
    const disk = Math.round(tgt.diskGib);
    return `${tgt.vcpus} vCPU · ${ram} GiB · ${disk} GiB ${tgt.storageKind}`;
  };

  return (
    <button
      type="button"
      role="radio"
      aria-checked={props.selected}
      disabled={!props.assessment.selectable}
      class={`flex w-full items-start gap-2 rounded-lg border px-2.5 py-1.5 text-start transition-colors focus-ring ${
        !props.assessment.selectable
          ? 'cursor-not-allowed border-bdr bg-surface-inset'
          : props.selected
            ? 'border-brand bg-brand/10'
            : 'border-bdr-subtle bg-surface-inset hover:border-bdr hover:bg-surface-hover'
      }`}
      data-testid={`execution-target-${props.assessment.target.id}`}
      data-target-id={props.assessment.target.id}
      data-verdict={props.assessment.verdict}
      data-selected={props.selected ? 'true' : 'false'}
      onClick={() => props.onSelect()}
    >
      <RadioIndicator selected={props.selected} disabled={!props.assessment.selectable} />
      <div class="min-w-0 flex-1 space-y-0.5">
        <div class="flex min-w-0 items-center gap-1.5">
          <span
            class={`min-w-0 flex-1 truncate text-xs font-medium ${
              !props.assessment.selectable ? 'text-primary' : 'text-heading'
            }`}
          >
            {props.assessment.target.label}
          </span>
          <span
            class={`flex-none rounded px-1.5 py-0.5 text-[11px] font-medium ${pill().className}`}
            data-testid="execution-target-verdict"
          >
            {pill().label}
          </span>
        </div>
        <p class="truncate font-mono text-[11px] text-primary/80">{specLine()}</p>
        <Show when={props.assessment.reason}>
          {reason => (
            <p
              class={`truncate text-[11px] font-medium ${
                props.assessment.verdict === 'does_not_fit'
                  ? 'text-status-error-text'
                  : props.assessment.verdict === 'fits_tight'
                    ? 'text-status-warning-text'
                    : 'text-secondary'
              }`}
              data-testid="execution-target-reason"
            >
              {reason()}
            </p>
          )}
        </Show>
      </div>
    </button>
  );
}

function RowsSkeleton(): JSX.Element {
  return (
    <div class="space-y-2 px-1 py-1" aria-label={format(t`Loading`)}>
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

  const localAssessment = () => vm.localFleetAssessment();
  const ahCloud = () => vm.agentHarborCloudTarget();

  return (
    <aside
      class="@container flex h-full min-h-0 flex-col overflow-hidden"
      aria-label={format(t`Fleet`)}
      data-testid="home-fleet-sidebar"
    >
      {/* Header band aligned with the left sidebar top row (--spacing-sidebar-header). */}
      <header class="flex h-sidebar-header flex-none items-center gap-2 border-b border-bdr px-3">
        <span class={`h-2 w-2 flex-none rounded-full ${statusDot()}`} aria-hidden="true" />
        <h2 class="text-xs font-semibold text-heading">{format(t`Capacity`)}</h2>
        <span
          class="rounded bg-surface-inset px-1.5 py-0.5 text-[11px] font-medium tabular-nums text-status-success-text"
          data-testid="fleet-sidebar-launchable"
        >
          {(() => {
            const count = vm.launchableNowEstimate();
            return format(
              t({
                comment:
                  '{$count} is the estimated number of additional sessions ready to launch now',
              })`~${count} ready`,
            );
          })()}
        </span>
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
        <div class="divide-y divide-bdr-subtle">
          {/* 1. Live Fleet Activity & Throughput */}
          <section
            class="space-y-1.5 px-3 py-2"
            aria-label={format(t`Live activity`)}
            data-testid="fleet-sidebar-activity"
          >
            <div class="grid grid-cols-3 gap-1.5">
              <div
                class="flex items-baseline justify-between rounded-lg bg-surface-inset px-2 py-1"
                data-testid="fleet-metric-working"
              >
                <span class="text-[11px] text-secondary">{format(t`Working`)}</span>
                <span
                  class={`text-xs font-semibold tabular-nums ${
                    vm.workingCount() > 0 ? 'text-status-active-text' : 'text-heading'
                  }`}
                >
                  {vm.workingCount()}
                </span>
              </div>
              <div
                class="flex items-baseline justify-between rounded-lg bg-surface-inset px-2 py-1"
                data-testid="fleet-metric-waiting"
              >
                <span class="text-[11px] text-secondary">{format(t`Waiting`)}</span>
                <span
                  class={`text-xs font-semibold tabular-nums ${
                    vm.waitingCount() > 0 ? 'text-status-waiting-text' : 'text-heading'
                  }`}
                >
                  {vm.waitingCount()}
                </span>
              </div>
              <div
                class="flex items-baseline justify-between rounded-lg bg-surface-inset px-2 py-1"
                data-testid="fleet-metric-queued"
              >
                <span class="text-[11px] text-secondary">{format(t`Queued`)}</span>
                <span
                  class={`text-xs font-semibold tabular-nums ${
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
                  class="rounded-lg bg-surface-inset px-2 py-1"
                  data-testid="fleet-sidebar-throughput"
                >
                  <div class="flex items-baseline justify-between gap-2">
                    <span class="flex items-baseline gap-1 text-xs">
                      <Show when={burnGlyph(burn().position)}>
                        <span
                          class={`text-[11px] ${STATUS_TEXT_CLASS[burn().tone]}`}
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
                    <div class="mt-0.5 h-4 overflow-hidden">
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

            <Show when={vm.remedies().length > 0}>
              <div class="space-y-1 pt-0.5" data-testid="fleet-sidebar-remedies">
                <For each={vm.remedies().slice(0, 2)}>
                  {remedy => (
                    <button
                      type="button"
                      class="flex w-full items-center gap-1.5 rounded-md border border-bdr-subtle bg-surface-overlay px-2 py-1 text-start text-[11px] text-primary transition-colors hover:bg-surface-hover focus-ring"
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

          {/* 2. Inference Capacity — Aggregated by Provider / Account Type */}
          <section
            class="space-y-1.5 px-3 py-2"
            aria-label={format(t`Inference capacity`)}
            data-testid="fleet-sidebar-inference"
          >
            <div class="flex items-center justify-between gap-2">
              <h3 class={SIDEBAR_HEADING}>{format(t`Inference`)}</h3>
              <div class="flex items-center gap-2">
                <Show when={vm.inferenceByType().length > 0}>
                  <span
                    class="text-[11px] font-medium tabular-nums text-secondary"
                    data-testid="fleet-inference-total"
                  >
                    {(() => {
                      const count = vm.totalAdvisableConcurrent();
                      return format(
                        t({
                          comment:
                            '{$count} is total advisable concurrent sessions across providers',
                        })`up to ~${count} concurrent`,
                      );
                    })()}
                  </span>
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
              <Match when={vm.accountsState() === 'loading' && vm.inferenceByType().length === 0}>
                <RowsSkeleton />
              </Match>
              <Match when={vm.inferenceByType().length > 0}>
                <ul class="grid grid-cols-2 gap-1.5">
                  <For each={vm.inferenceByType()}>
                    {row => <InferenceTypeRow row={row} nowMs={vm.accountsNowMs()} />}
                  </For>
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
                          comment: 'Summary when per-provider breakdown is not loaded',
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

          {/* 3. Compute Capacity & One-Click Cloud-Fit Execution Picker */}
          <section
            class="space-y-2 px-3 py-2"
            aria-label={format(t`Execution target`)}
            data-testid="fleet-sidebar-compute"
          >
            <div class="flex flex-wrap items-center justify-between gap-1.5">
              <h3 class={SIDEBAR_HEADING}>{format(t`Where to run`)}</h3>
              <span
                class="font-mono text-[11px] tabular-nums text-secondary"
                title={vm.workspaceFootprint().workspaceName}
                data-testid="fleet-workspace-footprint"
              >
                {(() => {
                  const disk = vm.workspaceFootprint().diskNeededGib.toFixed(1);
                  const ram = vm.workspaceFootprint().peakRamGib.toFixed(1);
                  return format(
                    t({
                      comment: '{$disk} and {$ram} are GiB numbers for workspace footprint',
                    })`${disk} GiB disk · ${ram} GiB RAM`,
                  );
                })()}
              </span>
            </div>

            <div
              class="space-y-2"
              role="radiogroup"
              aria-label={format(t`Execution destination`)}
              data-testid="execution-target-picker"
            >
              {/* Destination 1: Your Fleet (Local / On-Prem) */}
              <div
                class={`rounded-lg border transition-colors ${
                  vm.selectedTargetId() === localAssessment().target.id
                    ? 'border-brand bg-brand/10'
                    : 'border-bdr-subtle bg-surface-inset'
                }`}
              >
                <button
                  type="button"
                  role="radio"
                  aria-checked={vm.selectedTargetId() === localAssessment().target.id}
                  disabled={!localAssessment().selectable}
                  class="flex w-full items-start gap-2 rounded-lg px-2.5 py-2 text-start transition-colors hover:bg-surface-hover/50 focus-ring disabled:cursor-not-allowed disabled:opacity-60"
                  data-testid="execution-target-local-fleet"
                  data-target-id="local-fleet"
                  data-verdict={localAssessment().verdict}
                  data-selected={
                    vm.selectedTargetId() === localAssessment().target.id ? 'true' : 'false'
                  }
                  onClick={() => vm.selectExecutionTarget(localAssessment().target.id)}
                >
                  <RadioIndicator
                    selected={vm.selectedTargetId() === localAssessment().target.id}
                    disabled={!localAssessment().selectable}
                  />
                  <div class="min-w-0 flex-1 space-y-1">
                    <div class="flex items-center gap-1.5">
                      <span class="text-xs font-semibold text-heading">
                        {format(t`Your Fleet`)}
                      </span>
                      <span class="rounded bg-surface-overlay px-1.5 py-0.5 text-[11px] text-secondary">
                        {format(t`Cross-OS CoW`)}
                      </span>
                      <Show when={localAssessment().onlineNodes !== undefined}>
                        <span
                          class="ms-auto text-[11px] tabular-nums text-secondary"
                          data-testid="fleet-sidebar-machine-counts"
                        >
                          {(() => {
                            const online = localAssessment().onlineNodes!;
                            const total = localAssessment().totalNodes ?? online;
                            return format(
                              t({
                                comment: '{$online} of {$total} fleet nodes currently online',
                              })`${online}/${total} online`,
                            );
                          })()}
                        </span>
                      </Show>
                    </div>
                    <p
                      class={`text-xs font-medium ${
                        (localAssessment().estimatedMoreSessions ?? 0) > 0
                          ? 'text-status-success-text'
                          : 'text-status-warning-text'
                      }`}
                      data-testid="fleet-local-headroom"
                    >
                      {localAssessment().reason}
                    </p>
                    <p class="font-mono text-[11px] tabular-nums text-secondary">
                      {(() => {
                        const cpu = Math.round(localAssessment().cpuUtilPercent ?? 0);
                        const ramUsed = localAssessment().ramUsedGib ?? 0;
                        const ramTotal = localAssessment().ramTotalGib ?? 0;
                        return format(
                          t({
                            comment:
                              '{$cpu} is CPU utilization %, {$ramUsed} and {$ramTotal} are GiB',
                          })`${cpu}% CPU · ${ramUsed}/${ramTotal} GiB RAM`,
                        );
                      })()}
                    </p>
                  </div>
                </button>

                {/* Compact live nodes list inside Your Fleet card */}
                <Show when={vm.machines().length > 0}>
                  <ul
                    class="grid grid-cols-2 gap-x-3 gap-y-0.5 border-t border-bdr-subtle/70 px-2.5 py-1"
                    data-testid="fleet-sidebar-machines"
                  >
                    <For each={vm.machines()}>{row => <MachineMicroRow row={row} />}</For>
                  </ul>
                </Show>
                <Show when={vm.machinesLoading() && vm.machines().length === 0}>
                  <div class="border-t border-bdr-subtle/70 px-2.5 py-1.5">
                    <RowsSkeleton />
                  </div>
                </Show>
                <Show when={vm.serversError() && vm.machines().length === 0}>
                  {err => (
                    <p
                      class="border-t border-bdr-subtle/70 px-2.5 py-1.5 text-xs text-status-error-text"
                      role="alert"
                    >
                      {err()}
                    </p>
                  )}
                </Show>
              </div>

              {/* Destination 2: Agent Harbor Cloud (beefy CoW NVMe instances) */}
              <div class="space-y-1.5">
                <div class="flex items-center justify-between px-0.5">
                  <span class="text-[11px] font-medium text-secondary">
                    {format(t`Managed cloud`)}
                  </span>
                </div>
                <CloudTargetButton
                  assessment={ahCloud()}
                  selected={vm.selectedTargetId() === ahCloud().target.id}
                  onSelect={() => vm.selectExecutionTarget(ahCloud().target.id)}
                />
              </div>

              {/* Destination 3: Upstream Provider Clouds */}
              <div class="space-y-1" data-testid="fleet-upstream-clouds">
                <div class="flex items-center justify-between px-0.5">
                  <span class="text-[11px] font-medium text-secondary">
                    {format(t`Upstream provider clouds`)}
                  </span>
                </div>
                <div class="space-y-1">
                  <For each={vm.upstreamCloudTargets()}>
                    {assessment => (
                      <CloudTargetButton
                        assessment={assessment}
                        selected={vm.selectedTargetId() === assessment.target.id}
                        onSelect={() => vm.selectExecutionTarget(assessment.target.id)}
                      />
                    )}
                  </For>
                </div>
              </div>
            </div>
          </section>
        </div>
      </div>
    </aside>
  );
}
