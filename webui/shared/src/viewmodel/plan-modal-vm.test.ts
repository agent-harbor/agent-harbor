/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PlanModalVM tests (IP-M12).
 *
 * These tests verify that the WebUI Plan affordance:
 *   1. produces a `CreateTaskRequest` body whose `taskExecutor.mode` is
 *      `iterative-planning` and whose `iterativePlanning` bundle
 *      matches the shape emitted by the Rust resolver
 *      (`crates/ah-workflows/src/plan_resolver.rs::resolve_plan`),
 *   2. infers output paths from the goal using the same kebab-case
 *      rule the CLI surface uses,
 *   3. renders the phase event stream (Discovery / Draft / Review N /
 *      Fix N / FinalReview / Report) as the same human-friendly
 *      labels the TUI surface uses, with the most recent event marked
 *      `active`.
 *
 * Together, those guarantees underpin the IP-M12 verification tests:
 *   - `e2e_webui_plan_form_creates_task` — bundle matches CLI/TUI,
 *   - `e2e_webui_phase_events_render_live` — phase events render with
 *     `active`/`done`/`pending` statuses driven by the event stream.
 */

import { describe, expect, it } from 'vitest';
import {
  DEFAULT_MAX_ITERATIONS,
  DEFAULT_OUTPUT_DIRECTORY,
  OUTER_AGENT_PROMPT_PATH,
  PLAN_ITERATION_AUTO,
  PLAN_ITERATION_SINGLE,
  PLAN_PHASE_ORDER,
  PlanModalVM,
  SUB_AGENT_PROMPT_DISCOVERY,
  SUB_AGENT_PROMPT_STRUCTURAL_REVIEW,
  SUB_AGENT_PROMPT_TECHNICAL_REVIEW,
  buildIterativePlanningBundle,
  buildPhaseTimeline,
  buildPlanCreateTaskRequest,
  formatPlanEditorTemplate,
  inferOutputPath,
  phaseToStatusText,
  planIterationAsDisplayLabel,
  planIterationAsRequestValue,
  planIterationFixed,
  planIterationNext,
  planIterationPrev,
  stripTemplateComments,
} from './plan-modal-vm.js';

describe('PlanModalVM — iteration picker', () => {
  it('cycles auto → 1 → 2 → 3 → 5 → auto', () => {
    let p = PLAN_ITERATION_AUTO;
    expect(planIterationAsRequestValue(p)).toBe('auto');
    p = planIterationNext(p);
    expect(p).toEqual(PLAN_ITERATION_SINGLE);
    expect(planIterationAsRequestValue(p)).toBe('1');
    p = planIterationNext(p);
    expect(p).toEqual(planIterationFixed(2));
    p = planIterationNext(p);
    expect(p).toEqual(planIterationFixed(3));
    p = planIterationNext(p);
    expect(p).toEqual(planIterationFixed(5));
    p = planIterationNext(p);
    expect(p).toEqual(PLAN_ITERATION_AUTO);
  });

  it('cycles in reverse as well', () => {
    let p = PLAN_ITERATION_AUTO;
    p = planIterationPrev(p);
    expect(p).toEqual(planIterationFixed(5));
    p = planIterationPrev(p);
    expect(p).toEqual(planIterationFixed(3));
    p = planIterationPrev(p);
    expect(p).toEqual(planIterationFixed(2));
    p = planIterationPrev(p);
    expect(p).toEqual(PLAN_ITERATION_SINGLE);
    p = planIterationPrev(p);
    expect(p).toEqual(PLAN_ITERATION_AUTO);
  });

  it('renders display labels for the canonical picker values', () => {
    expect(planIterationAsDisplayLabel(PLAN_ITERATION_AUTO)).toBe('auto');
    expect(planIterationAsDisplayLabel(PLAN_ITERATION_SINGLE)).toBe('1 (single-pass)');
    expect(planIterationAsDisplayLabel(planIterationFixed(3))).toBe('3 iterations');
  });
});

describe('PlanModalVM — editor template + comment stripping', () => {
  it('substitutes placeholders in the editor template', () => {
    const text = formatPlanEditorTemplate('specs/Public/foo.milestones.org', 'auto');
    expect(text).toContain('Output goes to:   specs/Public/foo.milestones.org');
    expect(text).toContain('Iteration mode:   auto');
  });

  it('strips `#`-prefixed comment lines and trims surrounding whitespace', () => {
    const raw = '# header\n\nReal goal text.\n# trailing\nMore goal.\n';
    expect(stripTemplateComments(raw)).toBe('Real goal text.\nMore goal.');
  });
});

describe('PlanModalVM — output path inference', () => {
  it('infers a kebab-case stem under the default directory', () => {
    // 7-word inference cap: verb prefix `Add` and stopwords `to`/`the` are
    // dropped; the surviving tokens are kebab-joined up to the cap.
    const inferred = inferOutputPath(
      'Add per-tenant Postgres sharding to the billing service',
      DEFAULT_OUTPUT_DIRECTORY,
    );
    expect(inferred).toBe(
      'specs/Public/per-tenant-postgres-sharding-billing-service.milestones.org',
    );
  });

  it('drops the leading verb prefix', () => {
    expect(inferOutputPath('Implement OAuth2 device flow', DEFAULT_OUTPUT_DIRECTORY)).toBe(
      'specs/Public/oauth2-device-flow.milestones.org',
    );
  });

  it('falls back to `plan` for an empty goal', () => {
    expect(inferOutputPath('', DEFAULT_OUTPUT_DIRECTORY)).toBe('specs/Public/plan.milestones.org');
  });

  it('uses live preview placeholder until the user types', () => {
    const vm = new PlanModalVM({ goal: '', iteration: PLAN_ITERATION_AUTO });
    expect(vm.outputPreview).toBe('<inferred from goal>');

    vm.update({ goal: 'Add per-tenant Postgres sharding to billing' });
    expect(vm.outputPreview).toBe(
      'specs/Public/per-tenant-postgres-sharding-billing.milestones.org',
    );
  });

  it('honours an explicit override when set', () => {
    const vm = new PlanModalVM({
      goal: 'Add per-tenant Postgres sharding',
      iteration: PLAN_ITERATION_AUTO,
      outputOverride: 'specs/Public/Custom.milestones.org',
    });
    expect(vm.outputPreview).toBe('specs/Public/Custom.milestones.org');
    expect(vm.resolvedOutputPath).toBe('specs/Public/Custom.milestones.org');
  });
});

describe('PlanModalVM — submittability + validation', () => {
  it('is not submittable until a non-empty goal is present', () => {
    const vm = new PlanModalVM({ goal: '', iteration: PLAN_ITERATION_AUTO });
    expect(vm.isSubmittable).toBe(false);
    expect(vm.validationErrors).toEqual(['Goal is required']);

    vm.update({ goal: 'Add per-tenant sharding' });
    expect(vm.isSubmittable).toBe(true);
    expect(vm.validationErrors).toEqual([]);
  });

  it('is not submittable while a request is in flight', () => {
    const vm = new PlanModalVM({
      goal: 'Add per-tenant sharding',
      iteration: PLAN_ITERATION_AUTO,
      isSubmitting: true,
    });
    expect(vm.isSubmittable).toBe(false);
    expect(vm.submitButtonText).toBe('Creating...');
  });

  it('exposes default safety cap and directory when omitted', () => {
    const vm = new PlanModalVM({ goal: 'g', iteration: PLAN_ITERATION_AUTO });
    expect(vm.maxIterations).toBe(DEFAULT_MAX_ITERATIONS);
    expect(vm.directory).toBe(DEFAULT_OUTPUT_DIRECTORY);
  });
});

describe('PlanModalVM — request body matches CLI / TUI shape', () => {
  /**
   * The shape of the body must match what
   * `crates/ah-workflows/src/plan_resolver.rs::resolve_plan` emits,
   * so the WebUI's POST to /api/v1/tasks is byte-equivalent to the
   * CLI's and TUI's request bodies for the same inputs.
   *
   * This is the load-bearing test referenced by
   * IP-M12 :: e2e_webui_plan_form_creates_task.
   */
  it('iterative_planning_bundle_matches_cli_shape', () => {
    const vm = new PlanModalVM({
      goal: 'Add per-tenant Postgres sharding to billing',
      iteration: planIterationFixed(3),
      maxIterations: 7,
    });

    const body = vm.buildRequestBody('outer-agent-prompt-stub');

    // Top-level shape mirrors resolve_plan's JSON body:
    //   { prompt, taskExecutor: { engine, mode, iterativePlanning } }
    expect(body['prompt']).toBe('outer-agent-prompt-stub');
    const executor = body['taskExecutor'] as Record<string, unknown>;
    expect(executor['engine']).toBe('agent-harbor');
    expect(executor['mode']).toBe('iterative-planning');

    const bundle = executor['iterativePlanning'] as Record<string, unknown>;
    expect(bundle['goal']).toBe('Add per-tenant Postgres sharding to billing');
    expect(bundle['outputPath']).toBe(
      'specs/Public/per-tenant-postgres-sharding-billing.milestones.org',
    );
    expect(bundle['iteration']).toBe('3');
    expect(bundle['maxIterations']).toBe(7);
    expect(bundle['noFinalReview']).toBe(false);
    expect(bundle['outerAgentPrompt']).toBe(OUTER_AGENT_PROMPT_PATH);
    expect(bundle['directory']).toBe('specs/Public');
    expect(bundle['relatedSpecs']).toEqual([]);

    const subPrompts = bundle['subAgentPrompts'] as Record<string, unknown>;
    expect(subPrompts['discovery']).toBe(SUB_AGENT_PROMPT_DISCOVERY);
    expect(subPrompts['structuralReview']).toBe(SUB_AGENT_PROMPT_STRUCTURAL_REVIEW);
    expect(subPrompts['technicalReview']).toBe(SUB_AGENT_PROMPT_TECHNICAL_REVIEW);
  });

  it('threads related specs through into the bundle', () => {
    const vm = new PlanModalVM({
      goal: 'Add OAuth device flow',
      iteration: PLAN_ITERATION_AUTO,
      relatedSpecs: ['specs/Public/Auth.md', 'specs/Public/OAuth2.md'],
    });
    const body = vm.buildRequestBody('prompt');
    const bundle = (body['taskExecutor'] as Record<string, unknown>)['iterativePlanning'] as Record<
      string,
      unknown
    >;
    expect(bundle['relatedSpecs']).toEqual(['specs/Public/Auth.md', 'specs/Public/OAuth2.md']);
  });

  it('throws when the goal is empty even if the picker is set', () => {
    const vm = new PlanModalVM({ goal: '', iteration: PLAN_ITERATION_AUTO });
    expect(() => vm.buildRequestBody('prompt')).toThrow(/empty/i);
  });

  it('builds the same bundle via the pure helper as via the VM', () => {
    const vm = new PlanModalVM({
      goal: 'Add per-tenant sharding',
      iteration: PLAN_ITERATION_AUTO,
    });
    const bundleFromVM = (
      (vm.buildRequestBody('p') as Record<string, unknown>)['taskExecutor'] as Record<
        string,
        unknown
      >
    )['iterativePlanning'];

    const bundleFromHelper = buildIterativePlanningBundle({
      goal: 'Add per-tenant sharding',
      outputPath: 'specs/Public/per-tenant-sharding.milestones.org',
      iteration: 'auto',
      maxIterations: DEFAULT_MAX_ITERATIONS,
      noFinalReview: false,
      directory: DEFAULT_OUTPUT_DIRECTORY,
      relatedSpecs: [],
    });

    expect(bundleFromVM).toEqual(bundleFromHelper);
  });

  it('buildPlanCreateTaskRequest produces the same top-level shape as the VM', () => {
    const inputs = {
      goal: 'Add OAuth',
      outputPath: 'specs/Public/oauth.milestones.org',
      iteration: 'auto',
      maxIterations: DEFAULT_MAX_ITERATIONS,
      noFinalReview: false,
      directory: DEFAULT_OUTPUT_DIRECTORY,
      relatedSpecs: [],
    };
    const body = buildPlanCreateTaskRequest(inputs, 'prompt');
    expect(Object.keys(body).sort()).toEqual(['prompt', 'taskExecutor']);
    const executor = body['taskExecutor'] as Record<string, unknown>;
    expect(Object.keys(executor).sort()).toEqual(['engine', 'iterativePlanning', 'mode']);
  });
});

describe('PlanModalVM — related-spec multi-select toggling', () => {
  it('adds and removes paths on toggle', () => {
    const vm = new PlanModalVM({
      goal: 'g',
      iteration: PLAN_ITERATION_AUTO,
      availableRelatedSpecs: [{ path: 'specs/Public/A.md' }, { path: 'specs/Public/B.md' }],
    });
    expect(vm.relatedSpecs).toEqual([]);
    vm.toggleRelatedSpec('specs/Public/A.md');
    expect(vm.relatedSpecs).toEqual(['specs/Public/A.md']);
    vm.toggleRelatedSpec('specs/Public/B.md');
    expect(vm.relatedSpecs).toEqual(['specs/Public/A.md', 'specs/Public/B.md']);
    vm.toggleRelatedSpec('specs/Public/A.md');
    expect(vm.relatedSpecs).toEqual(['specs/Public/B.md']);
  });
});

describe('PlanModalVM — phase event rendering', () => {
  it('phaseToStatusText returns canonical labels with iteration indices', () => {
    expect(phaseToStatusText('Discovery')).toBe('Discovery');
    expect(phaseToStatusText('Draft')).toBe('Draft');
    expect(phaseToStatusText('Review', 2)).toBe('Review 2');
    expect(phaseToStatusText('Review')).toBe('Review');
    expect(phaseToStatusText('Fix', 3)).toBe('Fix 3');
    expect(phaseToStatusText('FinalReview')).toBe('Final Review');
    expect(phaseToStatusText('Report')).toBe('Report');
    expect(phaseToStatusText('Custom')).toBe('Custom');
  });

  it('renders an empty timeline as all phases pending', () => {
    const rows = buildPhaseTimeline([]);
    expect(rows.map(r => r.phase)).toEqual([...PLAN_PHASE_ORDER]);
    expect(rows.every(r => r.status === 'pending')).toBe(true);
  });

  /**
   * Load-bearing test for the IP-M12 verification deliverable
   * `e2e_webui_phase_events_render_live`. The fixture walks the
   * orchestrator phase stream end-to-end and verifies the timeline
   * marks completed phases as `done`, the latest as `active`, and
   * future phases as `pending`.
   */
  it('e2e_webui_phase_events_render_live: classifies past / present / future phases', () => {
    const events = [
      { phase: 'Discovery', ts: 1 },
      { phase: 'Draft', ts: 2 },
      { phase: 'Review', iteration: 1, ts: 3 },
      { phase: 'Fix', iteration: 1, ts: 4 },
      { phase: 'Review', iteration: 2, ts: 5 },
    ];
    const rows = buildPhaseTimeline(events);

    const byKey = (phase: string, iter?: number) =>
      rows.find(r => r.phase === phase && r.iteration === iter)!;

    expect(byKey('Discovery').status).toBe('done');
    expect(byKey('Draft').status).toBe('done');
    expect(byKey('Review', 1).status).toBe('done');
    expect(byKey('Fix', 1).status).toBe('done');
    expect(byKey('Review', 2).status).toBe('active');
    // Future phases are pending until the orchestrator advances.
    expect(byKey('FinalReview').status).toBe('pending');
    expect(byKey('Report').status).toBe('pending');
  });

  it('handles unsorted timestamps by ordering events chronologically', () => {
    const events = [
      { phase: 'Draft', ts: 2 },
      { phase: 'Discovery', ts: 1 },
      { phase: 'Review', iteration: 1, ts: 3 },
    ];
    const rows = buildPhaseTimeline(events);
    expect(rows.find(r => r.phase === 'Discovery')!.status).toBe('done');
    expect(rows.find(r => r.phase === 'Draft')!.status).toBe('done');
    expect(rows.find(r => r.phase === 'Review' && r.iteration === 1)!.status).toBe('active');
  });
});
