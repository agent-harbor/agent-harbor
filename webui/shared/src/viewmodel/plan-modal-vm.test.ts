/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PlanModalVM tests (IP-M12).
 *
 * These tests verify that the WebUI Plan affordance:
 *   1. produces a `CreateTaskRequest` body whose `prompt` field carries
 *      the `/plan iterations=<v>` workflow directive followed by the
 *      goal text — the standard task-creation shape with no special
 *      `taskExecutor.mode` or `iterativePlanning` bundle (the planning
 *      flow is implemented as a prompt generator that drives one agent
 *      invocation; the daemon's plan resolver substitutes the directive
 *      server-side);
 *   2. infers output paths from the goal using the same kebab-case
 *      rule the CLI surface uses,
 *   3. renders the phase event stream (Discovery / Draft / Review N /
 *      Fix N / FinalReview / Report) as the same human-friendly
 *      labels the TUI surface uses, with the most recent event marked
 *      `active`.
 */

import { describe, expect, it } from 'vitest';
import {
  DEFAULT_OUTPUT_DIRECTORY,
  PLAN_ITERATION_AUTO,
  PLAN_ITERATION_SINGLE,
  PLAN_PHASE_ORDER,
  PlanModalVM,
  buildPhaseTimeline,
  buildPlanCreateTaskRequest,
  buildPlanDirective,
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
    expect(text).toContain('Iterations:       auto');
  });

  it('strips `#`-prefixed comment lines and trims surrounding whitespace', () => {
    const raw = '# header\n\nReal goal text.\n# trailing\nMore goal.\n';
    expect(stripTemplateComments(raw)).toBe('Real goal text.\nMore goal.');
  });
});

describe('PlanModalVM — output path inference', () => {
  it('infers a kebab-case stem under the default directory', () => {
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

  it('exposes default directory when omitted', () => {
    const vm = new PlanModalVM({ goal: 'g', iteration: PLAN_ITERATION_AUTO });
    expect(vm.directory).toBe(DEFAULT_OUTPUT_DIRECTORY);
  });
});

describe('PlanModalVM — request body shape', () => {
  /**
   * The WebUI submits a standard `CreateTaskRequest`. The request body's
   * `prompt` field carries the `/plan iterations=<v>` workflow
   * directive; the daemon's `plan_resolver` substitutes that directive
   * into the outer-agent prompt server-side, keeping the WebUI, TUI,
   * and CLI surfaces consistent without each one having to load the
   * template.
   */
  it('iterative_planning_directive_matches_expected_shape', () => {
    const vm = new PlanModalVM({
      goal: 'Add per-tenant Postgres sharding to billing',
      iteration: planIterationFixed(3),
    });

    const body = vm.buildRequestBody();

    expect(typeof body['prompt']).toBe('string');
    const prompt = body['prompt'] as string;
    expect(prompt.startsWith('/plan ')).toBe(true);
    expect(prompt).toContain('iterations=3');
    expect(prompt).toContain(
      'output=specs/Public/per-tenant-postgres-sharding-billing.milestones.org',
    );
    expect(prompt).toContain('directory=specs/Public');
    expect(prompt).toContain('Add per-tenant Postgres sharding to billing');

    const executor = body['taskExecutor'] as Record<string, unknown>;
    expect(executor['engine']).toBe('agent-harbor');
    // The simpler architecture emits no special mode/bundle.
    expect(executor['mode']).toBeUndefined();
    expect(executor['iterativePlanning']).toBeUndefined();
  });

  it('threads related specs through into the directive', () => {
    const vm = new PlanModalVM({
      goal: 'Add OAuth device flow',
      iteration: PLAN_ITERATION_AUTO,
      relatedSpecs: ['specs/Public/Auth.md', 'specs/Public/OAuth2.md'],
    });
    const body = vm.buildRequestBody();
    const prompt = body['prompt'] as string;
    expect(prompt).toContain('related-specs=specs/Public/Auth.md,specs/Public/OAuth2.md');
  });

  it('throws when the goal is empty', () => {
    const vm = new PlanModalVM({ goal: '', iteration: PLAN_ITERATION_AUTO });
    expect(() => vm.buildRequestBody()).toThrow(/empty/i);
  });

  it('buildPlanCreateTaskRequest produces the standard task-creation shape', () => {
    const inputs = {
      goal: 'Add OAuth',
      outputPath: 'specs/Public/oauth.milestones.org',
      iteration: 'auto',
      directory: DEFAULT_OUTPUT_DIRECTORY,
      relatedSpecs: [],
    };
    const body = buildPlanCreateTaskRequest(inputs);
    expect(Object.keys(body).sort()).toEqual(['prompt', 'taskExecutor']);
    const executor = body['taskExecutor'] as Record<string, unknown>;
    expect(Object.keys(executor)).toEqual(['engine']);
    expect(executor['engine']).toBe('agent-harbor');
  });

  it('buildPlanDirective composes the /plan workflow directive', () => {
    const directive = buildPlanDirective({
      goal: 'Goal text',
      outputPath: 'specs/Public/goal-text.milestones.org',
      iteration: 'auto',
      directory: DEFAULT_OUTPUT_DIRECTORY,
      relatedSpecs: [],
    });
    expect(directive.startsWith('/plan ')).toBe(true);
    expect(directive).toContain('iterations=auto');
    expect(directive).toContain('output=specs/Public/goal-text.milestones.org');
    expect(directive.endsWith('Goal text')).toBe(true);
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
   * As the agent advances through Discovery → Draft → Review 1 → Fix 1
   * → Review 2, the timeline must mark earlier rows `done`, the latest
   * `active`, and future rows `pending`.
   */
  it('classifies past / present / future phases from a phase event stream', () => {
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
