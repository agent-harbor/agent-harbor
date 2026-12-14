/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Plan page's View (IP-M12): the goal, iterations, output path (with its
 * live preview) and related specs form, drawn from its ViewModel.
 */

import { For, Show, type JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import {
  DEFAULT_OUTPUT_DIRECTORY,
  PLAN_ITERATION_OPTIONS,
  planIterationAsDisplayLabel,
  planIterationAsRequestValue,
} from '@agent-harbor/webui-shared/viewmodel/plan-modal-vm';

import type { PlanPageVM } from './plan-page-vm';

/** The related-specs field's example: spec paths, shown as they are. */
const RELATED_SPECS_EXAMPLE = 'specs/Auth.md, specs/OAuth2.md';

/** The iteration values the iteration mode's help names; typed as they are. */
const ITERATION_AUTO = 'auto';
const ITERATION_SINGLE = '1';

export function PlanPageView(props: { vm: PlanPageVM }): JSX.Element {
  const vm = props.vm;
  return (
    <div class="h-full overflow-y-auto bg-surface-page">
      <div class="mx-auto max-w-3xl px-6 py-8" data-testid="plan-page">
        <header class="mb-6">
          <h1 class="text-xl font-semibold text-heading">{format(t({ ctx: 'noun' })`Plan`)}</h1>
          <p class="mt-1 text-sm text-secondary">
            {format(
              t`Draft a milestone file from a high-level goal. The outer agent runs the iterative planning workflow until the structural and technical reviewers converge on a clean milestone draft.`,
            )}
          </p>
        </header>

        <form
          class="space-y-6"
          onSubmit={event => {
            event.preventDefault();
            void vm.submit();
          }}
        >
          <div>
            <label for="plan-goal" class="block text-sm font-medium text-heading">
              {format(t`Goal`)}
            </label>
            <p class="mt-1 text-xs text-muted">
              {format(
                t`Describe what is being built, not how. Lines beginning with # are treated as comments and stripped before submission.`,
              )}
            </p>
            <textarea
              id="plan-goal"
              data-testid="plan-goal-textarea"
              class="mt-2 block h-64 w-full rounded border border-bdr bg-surface-card px-3 py-2 font-mono text-sm text-primary focus:border-brand/50 focus:outline-none"
              value={vm.state().goal}
              onInput={event => vm.setGoal(event.currentTarget.value)}
              placeholder={format(
                t({
                  comment: 'An example planning goal.',
                })`Add per-tenant Postgres sharding to billing...`,
              )}
              dir="auto"
            />
          </div>

          <div class="grid grid-cols-1 gap-6 md:grid-cols-2">
            <div>
              <label for="plan-iteration" class="block text-sm font-medium text-heading">
                {format(t`Iteration mode`)}
              </label>
              <p class="mt-1 text-xs text-muted">
                {(() => {
                  const auto = ITERATION_AUTO;
                  const single = ITERATION_SINGLE;
                  return format(
                    t({
                      comment:
                        'auto and single are the iteration values "auto" and "1", typed as they are.',
                    })`${auto} runs the convergence loop with the default safety cap; ${single} emits a single-pass draft; an explicit count fixes the number of review/fix cycles.`,
                  );
                })()}
              </p>
              <select
                id="plan-iteration"
                data-testid="plan-iteration-select"
                class="mt-2 block w-full rounded border border-bdr bg-surface-card px-3 py-2 text-sm text-primary focus:border-brand/50 focus:outline-none"
                value={planIterationAsRequestValue(vm.state().iteration)}
                onChange={event => vm.setIteration(event.currentTarget.value)}
              >
                <For each={PLAN_ITERATION_OPTIONS}>
                  {option => (
                    <option value={planIterationAsRequestValue(option)}>
                      {planIterationAsDisplayLabel(option)}
                    </option>
                  )}
                </For>
              </select>
            </div>

            <div>
              <label for="plan-output" class="block text-sm font-medium text-heading">
                {format(t`Output path`)}
              </label>
              <p class="mt-1 text-xs text-muted">
                {format(
                  t`Leave empty to use the inferred path. The inferred path updates as you type the goal.`,
                )}
              </p>
              <input
                id="plan-output"
                data-testid="plan-output-input"
                type="text"
                class="mt-2 block w-full rounded border border-bdr bg-surface-card px-3 py-2 font-mono text-sm text-primary focus:border-brand/50 focus:outline-none"
                value={vm.state().outputOverride}
                onInput={event => vm.setOutputOverride(event.currentTarget.value)}
                placeholder={`${DEFAULT_OUTPUT_DIRECTORY}/...`}
                dir="ltr"
              />
              <p class="mt-2 text-xs text-secondary" data-testid="plan-output-preview">
                {format(t({ comment: 'Followed by the path the plan is written to.' })`Preview:`)}{' '}
                <span class="font-mono" dir="ltr">
                  {vm.plan().outputPreview}
                </span>
              </p>
            </div>
          </div>

          <div>
            <label for="plan-related-specs" class="block text-sm font-medium text-heading">
              {format(t`Related specs`)}
            </label>
            <p class="mt-1 text-xs text-muted">
              {format(
                t`Workspace-relative spec paths, comma- or newline-separated. Surfaced to the outer agent as related reading. A dedicated multi-select picker pulling from the repository spec tree is deferred — see the IP-M12 implementation notes.`,
              )}
            </p>
            <textarea
              id="plan-related-specs"
              data-testid="plan-related-specs-textarea"
              class="mt-2 block h-20 w-full rounded border border-bdr bg-surface-card px-3 py-2 font-mono text-sm text-primary focus:border-brand/50 focus:outline-none"
              value={vm.state().relatedSpecsRaw}
              onInput={event => vm.setRelatedSpecs(event.currentTarget.value)}
              placeholder={RELATED_SPECS_EXAMPLE}
              dir="ltr"
            />
          </div>

          <Show when={vm.submitError()}>
            <div
              class="rounded border border-status-error/40 bg-status-error-bg px-3 py-2 text-sm text-status-error-text"
              data-testid="plan-submit-error"
            >
              {vm.submitError()}
            </div>
          </Show>

          <div class="flex items-center gap-3">
            <button
              type="submit"
              data-testid="plan-submit-button"
              disabled={!vm.plan().isSubmittable}
              class="btn btn-primary"
            >
              {vm.plan().submitButtonText}
            </button>
            <Show when={vm.plan().validationErrors.length > 0}>
              <span class="text-xs text-muted" data-testid="plan-validation-hint">
                {vm.plan().validationErrors.join(', ')}
              </span>
            </Show>
          </div>
        </form>
      </div>
    </div>
  );
}
