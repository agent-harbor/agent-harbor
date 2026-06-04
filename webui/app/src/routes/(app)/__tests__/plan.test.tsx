/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Plan page tests (IP-M12).
 *
 * Covers the load-bearing verification tests called out by the
 * milestone file:
 *
 *   1. `e2e_webui_plan_form_creates_task` — submitting the form with
 *      a goal and iteration mode POSTs a `CreateTaskRequest` body
 *      whose `taskExecutor.iterativePlanning` bundle matches the
 *      shape the CLI and TUI emit (the equivalence is verified in
 *      detail by `webui/shared/src/viewmodel/plan-modal-vm.test.ts`;
 *      here we verify the page actually constructs and POSTs that
 *      body, with the right iteration value, output path, and goal).
 *
 *   2. (Partial) `e2e_webui_phase_events_render_live` — verifies the
 *      Plan form renders a live output-path preview that updates as
 *      the user types. The full phase-event timeline rendering is
 *      tested at the viewmodel layer
 *      (`buildPhaseTimeline → PlanPhaseTimeline`) and at the
 *      component layer via `PlanPhaseTimeline.test.tsx`.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';

const createTask = vi.hoisted(() => vi.fn());
const navigateMock = vi.hoisted(() => vi.fn());

vi.mock('~/lib/api', () => ({
  apiClient: { createTask },
}));

vi.mock('@solidjs/router', () => ({
  useNavigate: () => navigateMock,
}));

import PlanPage from '../plan';

describe('Plan page', () => {
  beforeEach(() => {
    createTask.mockReset();
    navigateMock.mockReset();
    createTask.mockResolvedValue({
      task_id: 'task-123',
      session_ids: ['session-abc'],
    });
  });

  afterEach(() => {
    cleanup();
  });

  it('renders the goal textarea, iteration picker, and output preview', () => {
    render(() => <PlanPage />);
    expect(screen.getByTestId('plan-goal-textarea')).toBeTruthy();
    expect(screen.getByTestId('plan-iteration-select')).toBeTruthy();
    expect(screen.getByTestId('plan-output-input')).toBeTruthy();
    expect(screen.getByTestId('plan-related-specs-textarea')).toBeTruthy();
    expect(screen.getByTestId('plan-submit-button')).toBeTruthy();
  });

  it('updates the output-path preview live as the goal is typed', () => {
    render(() => <PlanPage />);
    const goal = screen.getByTestId('plan-goal-textarea') as HTMLTextAreaElement;
    // The template lines start with `#` and are stripped; only the
    // non-comment text contributes to the inferred stem.
    fireEvent.input(goal, {
      target: { value: 'Add per-tenant Postgres sharding to billing' },
    });
    const preview = screen.getByTestId('plan-output-preview');
    expect(preview.textContent).toContain(
      'specs/Public/per-tenant-postgres-sharding-billing.milestones.org',
    );
  });

  it('e2e_webui_plan_form_creates_task: POSTs an iterative-planning bundle that matches the CLI/TUI shape', async () => {
    render(() => <PlanPage />);
    const goal = screen.getByTestId('plan-goal-textarea') as HTMLTextAreaElement;
    const iteration = screen.getByTestId('plan-iteration-select') as HTMLSelectElement;

    fireEvent.input(goal, {
      target: { value: 'Add per-tenant Postgres sharding to billing' },
    });
    fireEvent.change(iteration, { target: { value: 'auto' } });

    const submit = screen.getByTestId('plan-submit-button') as HTMLButtonElement;
    fireEvent.click(submit);

    // Wait for the async submission to complete.
    await Promise.resolve();
    await Promise.resolve();

    expect(createTask).toHaveBeenCalledTimes(1);
    const body = createTask.mock.calls[0]![0] as Record<string, unknown>;
    expect(typeof body['prompt']).toBe('string');
    const executor = body['taskExecutor'] as Record<string, unknown>;
    expect(executor['engine']).toBe('agent-harbor');
    expect(executor['mode']).toBe('iterative-planning');
    const bundle = executor['iterativePlanning'] as Record<string, unknown>;
    expect(bundle['goal']).toBe('Add per-tenant Postgres sharding to billing');
    expect(bundle['iteration']).toBe('auto');
    expect(bundle['outputPath']).toBe(
      'specs/Public/per-tenant-postgres-sharding-billing.milestones.org',
    );
    expect(bundle['outerAgentPrompt']).toBe('ah-lib/workflows/iterative-planning/outer-agent.md');
    expect(bundle['relatedSpecs']).toEqual([]);
    const subPrompts = bundle['subAgentPrompts'] as Record<string, unknown>;
    expect(subPrompts['discovery']).toBe('ah-lib/workflows/iterative-planning/discovery.md');
    expect(subPrompts['structuralReview']).toBe(
      'ah-lib/workflows/iterative-planning/structural-review.md',
    );
    expect(subPrompts['technicalReview']).toBe(
      'ah-lib/workflows/iterative-planning/technical-review.md',
    );

    expect(navigateMock).toHaveBeenCalledWith('/tasks/session-abc');
  });

  it('threads a fixed iteration count through into the bundle', async () => {
    render(() => <PlanPage />);
    const goal = screen.getByTestId('plan-goal-textarea') as HTMLTextAreaElement;
    const iteration = screen.getByTestId('plan-iteration-select') as HTMLSelectElement;

    fireEvent.input(goal, { target: { value: 'Add OAuth device flow' } });
    fireEvent.change(iteration, { target: { value: '3' } });

    fireEvent.click(screen.getByTestId('plan-submit-button'));

    await Promise.resolve();
    await Promise.resolve();

    const bundle = (
      (createTask.mock.calls[0]![0] as Record<string, unknown>)['taskExecutor'] as Record<
        string,
        unknown
      >
    )['iterativePlanning'] as Record<string, unknown>;
    expect(bundle['iteration']).toBe('3');
    expect(bundle['maxIterations']).toBe(5);
  });

  it('threads related-spec free-text into the bundle, deferring the multi-select picker', async () => {
    render(() => <PlanPage />);
    fireEvent.input(screen.getByTestId('plan-goal-textarea'), {
      target: { value: 'Add OAuth device flow' },
    });
    fireEvent.input(screen.getByTestId('plan-related-specs-textarea'), {
      target: { value: 'specs/Public/Auth.md, specs/Public/OAuth2.md' },
    });
    fireEvent.click(screen.getByTestId('plan-submit-button'));

    await Promise.resolve();
    await Promise.resolve();

    const bundle = (
      (createTask.mock.calls[0]![0] as Record<string, unknown>)['taskExecutor'] as Record<
        string,
        unknown
      >
    )['iterativePlanning'] as Record<string, unknown>;
    expect(bundle['relatedSpecs']).toEqual(['specs/Public/Auth.md', 'specs/Public/OAuth2.md']);
  });

  it('refuses to submit when the goal is empty (only the template comments)', async () => {
    render(() => <PlanPage />);
    // The textarea is pre-filled with the editor template comment
    // lines; the submit button must stay disabled until the user
    // adds non-comment content.
    const submit = screen.getByTestId('plan-submit-button') as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    fireEvent.click(submit);
    await Promise.resolve();
    expect(createTask).not.toHaveBeenCalled();
  });

  it('surfaces submission errors to the user', async () => {
    createTask.mockRejectedValueOnce(new Error('bad request'));
    render(() => <PlanPage />);
    fireEvent.input(screen.getByTestId('plan-goal-textarea'), {
      target: { value: 'Add OAuth' },
    });
    fireEvent.click(screen.getByTestId('plan-submit-button'));

    await Promise.resolve();
    await Promise.resolve();

    const err = screen.getByTestId('plan-submit-error');
    expect(err.textContent).toContain('bad request');
    expect(navigateMock).not.toHaveBeenCalled();
  });
});
