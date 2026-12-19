/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Org-Chart & Heartbeat view (Workspace-Templates M6): the presentational root
 * of the `/org-chart` route. It renders the state of an {@link OrgChartVM} —
 * the Department & Role Topology Graph, Escalation Path Highlighter, Spend &
 * Circuit-Breaker Gauge, Recurring Heartbeats Timeline and the inspection
 * drawer — and routes every interaction back through the view-model.
 */

import { For, Show, createSignal, onCleanup, onMount } from 'solid-js';
import type { OrgQuestionAutomationMode } from '@agent-harbor/rest-client';

import { format, type Msg, t } from '@agent-harbor/webui-shared/l10n';

import { highlightedChain, type OrgChartVM } from '~/viewmodel/org-chart-vm';
import { EscalationPathHighlighter } from './EscalationPathHighlighter';
import { HeartbeatTimeline } from './HeartbeatTimeline';
import { OrgInspectionDrawer } from './OrgInspectionDrawer';
import { ShellSidePanel } from '../layout/ShellSidePanel';
import { OrgTopologyGraph } from './OrgTopologyGraph';
import { SpendBreakerGauge } from './SpendBreakerGauge';

/** Who answers blocking questions, as the summary names it. */
const QUESTION_AUTOMATION_LABEL: Record<OrgQuestionAutomationMode, Msg> = {
  manager: t({ comment: 'Who answers blocking questions: the workspace Manager agent.' })`Manager`,
  'oracle-consensus': t({
    comment: 'Who answers blocking questions: several independent models must agree.',
  })`Oracle consensus`,
};

export interface OrgChartPageViewProps {
  vm: OrgChartVM;
  /** Reference instant for relative times; defaults to the wall clock. */
  now?: () => Date;
}

export const OrgChartPageView = (props: OrgChartPageViewProps) => {
  const [state, setState] = createSignal(props.vm.getState());

  onMount(() => {
    const unsubscribe = props.vm.subscribe(setState);
    onCleanup(unsubscribe);
    void props.vm.refresh();
  });

  const now = () => (props.now ? props.now() : new Date());
  const highlighted = () => {
    const chart = state().chart;
    return chart ? highlightedChain(chart, state().highlightedCategory) : undefined;
  };

  return (
    <div class="flex h-full flex-col overflow-hidden lg:flex-row" data-testid="org-chart-view">
      <div class="min-w-0 flex-1 space-y-6 overflow-y-auto p-6">
        <header class="space-y-2">
          <h2 class="text-xl font-semibold text-heading">
            {format(t`Roles, agents and heartbeats`)}
          </h2>
          <Show when={state().workspaces.length > 1}>
            <label class="flex items-center gap-2 text-sm text-secondary">
              {format(t`Workspace`)}
              <select
                class="rounded border border-bdr-subtle bg-surface-page px-2 py-1 text-heading focus-ring"
                value={state().workspaceId}
                data-testid="workspace-select"
                onChange={event => void props.vm.selectWorkspace(event.currentTarget.value)}
              >
                <For each={state().workspaces}>
                  {workspace => (
                    <option value={workspace.id} dir="auto">
                      {workspace.name}
                    </option>
                  )}
                </For>
              </select>
            </label>
          </Show>
          <Show when={state().chart}>
            {chart => (
              <dl
                class="flex flex-wrap gap-x-6 gap-y-1 text-sm text-secondary"
                data-testid="org-summary"
              >
                <div class="flex gap-1">
                  <dt>{format(t`Organization:`)}</dt>
                  <dd class="text-heading" dir="auto">
                    {chart().orgName ?? format(t({ ctx: 'organization' })`unnamed`)}
                  </dd>
                </div>
                <div class="flex gap-1">
                  <dt>{format(t`Template:`)}</dt>
                  <dd class="text-heading" data-testid="summary-template" dir="auto">
                    {chart().templateTitle ??
                      chart().templateName ??
                      format(t({ ctx: 'template' })`none applied`)}
                  </dd>
                </div>
                <div class="flex gap-1">
                  <dt>{format(t`Autonomy:`)}</dt>
                  <dd class="text-heading" data-testid="summary-autonomy">
                    {chart().autonomyMode === 'zero-human'
                      ? format(t`Zero-human (unattended)`)
                      : format(t`1 human per department`)}
                  </dd>
                </div>
                <div class="flex gap-1">
                  <dt>{format(t({ comment: 'Who answers blocking questions.' })`Questions:`)}</dt>
                  <dd class="text-heading">
                    {format(QUESTION_AUTOMATION_LABEL[chart().questionAutomation])}
                  </dd>
                </div>
              </dl>
            )}
          </Show>
        </header>

        <Show when={state().error}>
          <div
            class="rounded-lg border border-status-error/40 bg-status-error-bg p-3 text-sm text-status-error-text"
            role="alert"
            data-testid="org-chart-error"
          >
            {state().error}
          </div>
        </Show>
        <Show when={state().loading && !state().chart}>
          <p class="text-sm text-secondary" data-testid="org-chart-loading">
            {format(t`Loading the organization…`)}
          </p>
        </Show>
        <Show when={!state().loading && !state().error && state().workspaces.length === 0}>
          <p class="text-sm text-secondary" data-testid="org-chart-no-workspaces">
            {format(t`No workspaces yet. Create one from the workspace switcher.`)}
          </p>
        </Show>

        <Show when={state().chart}>
          {chart => (
            <>
              <OrgTopologyGraph
                chart={chart()}
                highlighted={highlighted()}
                selection={state().selection}
                onSelect={selection => props.vm.select(selection)}
              />
              <EscalationPathHighlighter
                chart={chart()}
                highlighted={highlighted()}
                category={state().highlightedCategory}
                onToggle={category => props.vm.toggleCategory(category)}
              />
              <SpendBreakerGauge chart={chart()} />
              <HeartbeatTimeline
                heartbeats={chart().heartbeats}
                liveSources={chart().liveSources}
                schedulerRead={state().schedulerRead}
                scheduledTaskFor={heartbeat => props.vm.scheduledTaskFor(heartbeat)}
                runNowPending={state().runNowPending}
                runNowOutcome={state().runNowOutcome}
                onRunNow={heartbeat => void props.vm.runNow(heartbeat)}
                now={now()}
              />
            </>
          )}
        </Show>
      </div>
      {/* The inspector is the page's side panel, in the shell's right sidebar
          (WUI-SH-11); a click on a node shows it. */}
      <ShellSidePanel
        label={format(
          t({
            ctx: 'side panel',
            comment: 'The name of the side panel, shown in its toggle as "Toggle the inspector".',
          })`inspector`,
        )}
        revealOn={state().selection}
      >
        <Show
          when={state().chart && state().selection}
          fallback={
            <p class="p-4 text-sm text-secondary" data-testid="inspection-empty">
              {format(t`Select a role or a person in the chart to inspect it.`)}
            </p>
          }
        >
          <OrgInspectionDrawer
            chart={state().chart!}
            selection={state().selection!}
            onClose={() => props.vm.select(state().selection)}
          />
        </Show>
      </ShellSidePanel>
    </div>
  );
};
