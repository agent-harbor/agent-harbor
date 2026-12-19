/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Plan page's ViewModel (IP-M12): the form's state, the plan
 * viewmodel it feeds (`PlanModalVM`: validation, the output-path preview, the
 * request body), and the submission, which creates the task through the
 * page's services and opens it.
 *
 * Plan Page (IP-M12)
 *
 * Adds the WebUI "Plan" affordance described in
 * `milestones/Iterative-Planning.milestones.org` IP-M12. Mirrors the
 * CLI's `ah plan` and the TUI's Plan modal: the form captures a goal,
 * iteration mode (1 / auto / N), an optional output-path override, and
 * a list of related specs, then POSTs a request body to
 * `/api/v1/tasks` whose `prompt` field carries the `/plan
 * iterations=<v>` workflow directive (resolved server-side by the
 * shared `plan_resolver` helper, matching the CLI/TUI surfaces).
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

import { createEffect, createMemo, createSignal, type Accessor } from 'solid-js';
import {
  PLAN_ITERATION_AUTO,
  PLAN_ITERATION_SINGLE,
  PlanModalVM,
  formatPlanEditorTemplate,
  inferredFromGoalPlaceholder,
  type PlanIteration,
} from '@agent-harbor/webui-shared/viewmodel/plan-modal-vm';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import type { apiClient } from '../../lib/api.js';

export interface PlanPageServices {
  createTask: (typeof apiClient)['createTask'];
  navigate: (path: string) => void;
}

export interface PlanFormState {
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

export interface PlanPageVM {
  state: Accessor<PlanFormState>;
  plan: Accessor<PlanModalVM>;
  isSubmitting: Accessor<boolean>;
  submitError: Accessor<string | null>;
  setGoal: (goal: string) => void;
  /** `auto`, `1`, or a number of iterations from 2. */
  setIteration: (value: string) => void;
  setOutputOverride: (value: string) => void;
  setRelatedSpecs: (raw: string) => void;
  submit: () => Promise<void>;
}

export function createPlanPageVM(services: PlanPageServices): PlanPageVM {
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
      const initial = formatPlanEditorTemplate(inferredFromGoalPlaceholder(), 'auto');
      setState(prev => ({ ...prev, goal: initial }));
    }
  });

  const setGoal = (goal: string) => setState(prev => ({ ...prev, goal }));

  const setIteration = (value: string) => {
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

  const setOutputOverride = (outputOverride: string) =>
    setState(prev => ({ ...prev, outputOverride }));

  const setRelatedSpecs = (relatedSpecsRaw: string) =>
    setState(prev => ({ ...prev, relatedSpecsRaw }));

  const submit = async () => {
    if (!vm().isSubmittable) {
      setSubmitError(vm().validationErrors.join(', ') || format(t`Cannot submit yet`));
      return;
    }
    setIsSubmitting(true);
    setSubmitError(null);
    try {
      const body = vm().buildRequestBody();
      // The viewmodel builds a standard `CreateTaskRequest` whose
      // `prompt` field carries the `/plan iterations=<v>` workflow
      // directive. The daemon's plan resolver substitutes the directive
      // into the outer-agent prompt server-side. The body shape matches
      // the standard task-creation contract; we cast to `never` here
      // because the typed CreateTaskRequest interface is not exhaustive
      // for our small extension surface.
      // Started from the WebUI, so its feedback returns to the WebUI
      // (specs/Communication-Channels.md § "Channel Symmetry").
      const response = await services.createTask({
        ...(body as object),
        origin: { channel: 'webui' },
      } as never);
      const sessionId = response.session_ids[0] ?? response.task_id;
      services.navigate(`/tasks/${sessionId}`);
    } catch (error) {
      const message =
        error instanceof Error ? error.message : format(t`Failed to create plan task`);
      setSubmitError(message);
    } finally {
      setIsSubmitting(false);
    }
  };

  return {
    state,
    plan: vm,
    isSubmitting,
    submitError,
    setGoal,
    setIteration,
    setOutputOverride,
    setRelatedSpecs,
    submit,
  };
}
