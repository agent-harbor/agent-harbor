/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Specs tab's Milestones renderer (specs/Specialized-Spec-Renderers.md
 * § Milestones and plan files): the plan's next steps, then the shared
 * MilestoneTracker (the one milestone timeline: the task page's milestones
 * popup uses it too) with what the session changed marked per milestone.
 * The Verification entries and Implementation Details stay in the Tests and
 * Implementation Details tabs, which read the same file.
 */

import { createMemo, For, Show, type JSX } from 'solid-js';
import { format, t, tn } from '@agent-harbor/webui-shared/l10n';
import {
  MilestoneTracker,
  type MilestoneAnnotation,
} from '@agent-harbor/webui-shared/components/task-details/MilestoneTracker';

import { milestonesInput, type MilestoneChange } from './milestones-source';
import type { SpecRenderContext } from './registry';

function annotation(change: MilestoneChange): MilestoneAnnotation | undefined {
  switch (change.kind) {
    case 'added':
      return { chip: format(t({ ctx: 'milestone change' })`new`), tone: 'success' };
    case 'modified':
      return {
        chip: format(t({ ctx: 'milestone change' })`changed`),
        tone: 'brand',
        detail: change.details.join(' · '),
      };
    case 'removed':
      return undefined;
  }
}

export function MilestonesRenderer(props: { ctx: SpecRenderContext }): JSX.Element {
  const input = createMemo(() => milestonesInput(props.ctx.loaded));
  const words = () => props.ctx.filter.toLowerCase().split(/\s+/).filter(Boolean);
  const shown = createMemo(() => {
    const plan = input()?.plan;
    if (!plan) return [];
    return plan.milestones.filter(m => {
      const hay = `${m.id} ${m.title}`.toLowerCase();
      return words().every(w => hay.includes(w));
    });
  });
  const annotations = createMemo(() => {
    const out: Record<string, MilestoneAnnotation> = {};
    for (const [id, c] of input()?.changes ?? []) {
      const a = annotation(c);
      if (a) out[id] = a;
    }
    return out;
  });
  const removed = createMemo(
    () =>
      [...(input()?.changes ?? [])].filter(([, c]) => c.kind === 'removed') as [
        string,
        Extract<MilestoneChange, { kind: 'removed' }>,
      ][],
  );
  const changedCount = () => input()?.changes.size ?? 0;
  return (
    <Show
      when={input()}
      fallback={
        <p class="text-xs text-muted">{format(t`The milestones file could not be read.`)}</p>
      }
    >
      {i => (
        <div class="flex flex-col gap-3" data-testid="milestones-renderer">
          <header class="flex flex-col gap-1">
            <h3 class="text-sm font-semibold text-heading" dir="auto">
              {i().plan.title ?? i().path}
            </h3>
            <Show when={changedCount() > 0}>
              <p class="text-xs text-secondary" data-testid="milestones-changes">
                <span class="font-medium text-heading">{format(t`This session:`)}</span>{' '}
                {(() => {
                  const count = changedCount();
                  return format(
                    tn('{$count} milestone changed', '{$count} milestones changed', { count }),
                  );
                })()}
              </p>
            </Show>
            <Show when={i().plan.nextSteps}>
              {next => (
                <p class="rounded-md border border-bdr-subtle bg-surface-inset px-2.5 py-1.5 text-xs text-secondary">
                  <span class="font-medium text-heading">{format(t`Next steps:`)}</span>{' '}
                  <span dir="auto">{next()}</span>
                </p>
              )}
            </Show>
          </header>
          <MilestoneTracker
            milestones={shown()}
            {...(i().plan.currentMilestone ? { currentMilestone: i().plan.currentMilestone } : {})}
            annotations={annotations()}
            statusText={Object.fromEntries(i().plan.statusText)}
            showIds
          />
          <Show when={removed().length > 0}>
            <section aria-label={format(t`Removed milestones`)}>
              <h4 class="mb-1 text-[11px] font-semibold uppercase tracking-wide text-status-error-text">
                {format(t`Removed by this session`)}
              </h4>
              <ul class="flex flex-col gap-0.5 text-xs">
                <For each={removed()}>
                  {([id, c]) => (
                    <li class="text-muted line-through" data-testid={`milestone-removed-${id}`}>
                      <span class="font-mono">{id}</span> <span dir="auto">{c.title}</span>
                    </li>
                  )}
                </For>
              </ul>
            </section>
          </Show>
        </div>
      )}
    </Show>
  );
}
