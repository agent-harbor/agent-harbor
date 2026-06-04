/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Plan Page (IP-M12)
 *
 * Adds the WebUI "Plan" affordance described in
 * `specs/Public/Iterative-Planning.milestones.org` IP-M12. Mirrors the
 * CLI's `ah plan` and the TUI's Plan modal: the form captures a goal,
 * iteration mode (1 / auto / N), an optional output-path override, and
 * a list of related specs, then POSTs a request body to
 * `/api/v1/tasks` whose `taskExecutor.iterativePlanning` bundle
 * matches what the CLI and TUI surfaces produce.
 *
 * The live output-path preview is computed client-side by
 * `PlanModalVM` using the same kebab-case inference rule as the CLI
 * (see `plan-modal-vm.ts`).
 *
 * Related-spec discovery (a multi-select pulling from the repository's
 * spec directory) is *deferred* in this milestone: the daemon does not
 * yet expose a `listSpecs`-style REST endpoint that would let the WebUI
 * enumerate the spec tree. The form accepts free-text spec paths
 * instead, and the value flows through into the request bundle
 * unchanged. Wiring a real multi-select is tracked as a follow-up.
 */

import { Show, For, createSignal, createMemo, createEffect, type JSX } from 'solid-js';
import { useNavigate } from '@solidjs/router';

import {
  DEFAULT_OUTPUT_DIRECTORY,
  PLAN_ITERATION_AUTO,
  PLAN_ITERATION_OPTIONS,
  PLAN_ITERATION_SINGLE,
  PlanModalVM,
  formatPlanEditorTemplate,
  planIterationAsDisplayLabel,
  planIterationAsRequestValue,
  type PlanIteration,
} from '@agent-harbor/webui-shared/viewmodel/plan-modal-vm';
import { apiClient } from '../../lib/api.js';

/**
 * Stub outer-agent prompt used as the `prompt` field in the request
 * body. The backend's loop driver resolves the real outer-agent
 * template from `ah-lib/workflows/iterative-planning/outer-agent.md`
 * by file path (surfaced in the bundle as `outerAgentPrompt`); the
 * `prompt` string is informational and the daemon may re-derive it.
 */
const OUTER_AGENT_PROMPT_STUB =
  '[iterative-planning] See taskExecutor.iterativePlanning.outerAgentPrompt for the template.';

interface PlanFormState {
  goal: string;
  iteration: PlanIteration;
  outputOverride: string;
  /** Comma- or newline-separated spec paths (workspace-relative). */
  relatedSpecsRaw: string;
}

function parseRelatedSpecs(raw: string): string[] {
  return raw
    .split(/[\n,]+/)
    .map(s => s.trim())
    .filter(s => s.length > 0);
}

export default function PlanPage(): JSX.Element {
  const navigate = useNavigate();

  const [state, setState] = createSignal<PlanFormState>({
    goal: '',
    iteration: PLAN_ITERATION_AUTO,
    outputOverride: '',
    relatedSpecsRaw: '',
  });
  const [isSubmitting, setIsSubmitting] = createSignal(false);
  const [submitError, setSubmitError] = createSignal<string | null>(null);

  /**
   * Build a fresh viewmodel for every render. Pure presentation, no
   * reactive subscriptions needed beyond the form-state signal.
   */
  const vm = createMemo(() => {
    const s = state();
    const override = s.outputOverride.trim();
    return new PlanModalVM({
      goal: s.goal,
      iteration: s.iteration,
      ...(override.length > 0 ? { outputOverride: override } : {}),
      relatedSpecs: parseRelatedSpecs(s.relatedSpecsRaw),
      isSubmitting: isSubmitting(),
    });
  });

  // Pre-populate the goal textarea with the editor template the first
  // time the user lands on the page (parity with the TUI's
  // `PlanModalViewModel::new`).
  createEffect(() => {
    if (state().goal.length === 0) {
      const initial = formatPlanEditorTemplate('<inferred from goal>', 'auto');
      setState(prev => ({ ...prev, goal: initial }));
    }
  });

  const handleGoalInput = (event: InputEvent) => {
    const target = event.currentTarget as HTMLTextAreaElement;
    setState(prev => ({ ...prev, goal: target.value }));
  };

  const handleIterationChange = (event: Event) => {
    const target = event.currentTarget as HTMLSelectElement;
    const value = target.value;
    if (value === 'auto') {
      setState(prev => ({ ...prev, iteration: PLAN_ITERATION_AUTO }));
      return;
    }
    if (value === '1') {
      setState(prev => ({ ...prev, iteration: PLAN_ITERATION_SINGLE }));
      return;
    }
    const n = Number.parseInt(value, 10);
    if (Number.isFinite(n) && n >= 2) {
      setState(prev => ({ ...prev, iteration: { kind: 'fixed', n } }));
    }
  };

  const handleOutputOverrideInput = (event: InputEvent) => {
    const target = event.currentTarget as HTMLInputElement;
    setState(prev => ({ ...prev, outputOverride: target.value }));
  };

  const handleRelatedSpecsInput = (event: InputEvent) => {
    const target = event.currentTarget as HTMLTextAreaElement;
    setState(prev => ({ ...prev, relatedSpecsRaw: target.value }));
  };

  const handleSubmit = async (event: Event) => {
    event.preventDefault();
    if (!vm().isSubmittable) {
      setSubmitError(vm().validationErrors.join(', ') || 'Cannot submit yet');
      return;
    }
    setIsSubmitting(true);
    setSubmitError(null);
    try {
      const body = vm().buildRequestBody(OUTER_AGENT_PROMPT_STUB);
      // The current `CreateTaskRequest` TS type doesn't describe the
      // `iterativePlanning` bundle (the contract for IP-M12 lives in
      // `ah-rest-api-contract`). We bypass the typed wrapper and POST
      // the body directly so the WebUI doesn't drag the type update
      // across packages; the bundle is verified by the viewmodel's
      // tests instead.
      const response = await apiClient.createTask(body as never);
      const sessionId = response.session_ids[0] ?? response.task_id;
      navigate(`/tasks/${sessionId}`);
    } catch (error) {
      const message = error instanceof Error ? error.message : 'Failed to create plan task';
      setSubmitError(message);
    } finally {
      setIsSubmitting(false);
    }
  };

  return (
    <div class="h-full overflow-y-auto bg-surface-page">
      <div class="mx-auto max-w-3xl px-6 py-8" data-testid="plan-page">
        <header class="mb-6">
          <h1 class="text-2xl font-semibold text-heading">Plan</h1>
          <p class="mt-1 text-sm text-secondary">
            Draft a milestone file from a high-level goal. The outer agent runs the iterative
            planning workflow until the structural and technical reviewers converge on a clean
            milestone draft.
          </p>
        </header>

        <form class="space-y-6" onSubmit={event => void handleSubmit(event)}>
          <div>
            <label for="plan-goal" class="block text-sm font-medium text-heading">
              Goal
            </label>
            <p class="mt-1 text-xs text-muted">
              Describe what is being built, not how. Lines beginning with{' '}
              <code class="font-mono">#</code> are treated as comments and stripped before
              submission.
            </p>
            <textarea
              id="plan-goal"
              data-testid="plan-goal-textarea"
              class="mt-2 block h-64 w-full rounded border border-bdr bg-surface-card px-3 py-2 font-mono text-sm text-primary focus:border-brand/50 focus:outline-none"
              value={state().goal}
              onInput={handleGoalInput}
              placeholder="Add per-tenant Postgres sharding to billing..."
            />
          </div>

          <div class="grid grid-cols-1 gap-6 md:grid-cols-2">
            <div>
              <label for="plan-iteration" class="block text-sm font-medium text-heading">
                Iteration mode
              </label>
              <p class="mt-1 text-xs text-muted">
                <span class="font-mono">auto</span> runs the convergence loop with the default
                safety cap; <span class="font-mono">1</span> emits a single-pass draft; an explicit
                count fixes the number of review/fix cycles.
              </p>
              <select
                id="plan-iteration"
                data-testid="plan-iteration-select"
                class="mt-2 block w-full rounded border border-bdr bg-surface-card px-3 py-2 text-sm text-primary focus:border-brand/50 focus:outline-none"
                value={planIterationAsRequestValue(state().iteration)}
                onChange={handleIterationChange}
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
                Output path
              </label>
              <p class="mt-1 text-xs text-muted">
                Leave empty to use the inferred path. The inferred path updates as you type the
                goal.
              </p>
              <input
                id="plan-output"
                data-testid="plan-output-input"
                type="text"
                class="mt-2 block w-full rounded border border-bdr bg-surface-card px-3 py-2 font-mono text-sm text-primary focus:border-brand/50 focus:outline-none"
                value={state().outputOverride}
                onInput={handleOutputOverrideInput}
                placeholder={`${DEFAULT_OUTPUT_DIRECTORY}/...`}
              />
              <p class="mt-2 text-xs text-secondary" data-testid="plan-output-preview">
                Preview: <span class="font-mono">{vm().outputPreview}</span>
              </p>
            </div>
          </div>

          <div>
            <label for="plan-related-specs" class="block text-sm font-medium text-heading">
              Related specs
            </label>
            <p class="mt-1 text-xs text-muted">
              Workspace-relative spec paths, comma- or newline-separated. Surfaced to the outer
              agent as related reading. A dedicated multi-select picker pulling from the repository
              spec tree is deferred — see the IP-M12 implementation notes.
            </p>
            <textarea
              id="plan-related-specs"
              data-testid="plan-related-specs-textarea"
              class="mt-2 block h-20 w-full rounded border border-bdr bg-surface-card px-3 py-2 font-mono text-sm text-primary focus:border-brand/50 focus:outline-none"
              value={state().relatedSpecsRaw}
              onInput={handleRelatedSpecsInput}
              placeholder="specs/Public/Auth.md, specs/Public/OAuth2.md"
            />
          </div>

          <Show when={submitError()}>
            <div
              class="rounded border border-red-500/40 bg-red-500/10 px-3 py-2 text-sm text-red-300"
              data-testid="plan-submit-error"
            >
              {submitError()}
            </div>
          </Show>

          <div class="flex items-center gap-3">
            <button
              type="submit"
              data-testid="plan-submit-button"
              disabled={!vm().isSubmittable}
              class="rounded bg-brand-primary px-4 py-2 text-sm font-semibold text-black transition-colors duration-200 hover:bg-brand-primary/90 disabled:cursor-not-allowed disabled:opacity-50"
            >
              {vm().submitButtonText}
            </button>
            <Show when={vm().validationErrors.length > 0}>
              <span class="text-xs text-muted" data-testid="plan-validation-hint">
                {vm().validationErrors.join(', ')}
              </span>
            </Show>
          </div>
        </form>
      </div>
    </div>
  );
}
