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
 *      a goal and iterations setting POSTs a `CreateTaskRequest` body
 *      whose `prompt` field carries the `/plan iterations=<v>`
 *      workflow directive (the daemon's plan resolver substitutes the
 *      directive into the outer-agent prompt server-side; the WebUI
 *      doesn't need to load the template itself).
 *
 *   2. (Partial) `e2e_webui_phase_events_render_live` — verifies the
 *      Plan form renders a live output-path preview that updates as
 *      the user types. The full phase-event timeline rendering is
 *      tested at the viewmodel layer (`buildPhaseTimeline →
 *      PlanPhaseTimeline`) and at the component layer via
 *      `PlanPhaseTimeline.test.tsx`.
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
    fireEvent.input(goal, {
      target: { value: 'Add per-tenant Postgres sharding to billing' },
    });
    const preview = screen.getByTestId('plan-output-preview');
    expect(preview.textContent).toContain(
      'milestones/per-tenant-postgres-sharding-billing.milestones.org',
    );
  });

  it('e2e_webui_plan_form_creates_task: POSTs a /plan iterations directive matching CLI/TUI shape', async () => {
    render(() => <PlanPage />);
    const goal = screen.getByTestId('plan-goal-textarea') as HTMLTextAreaElement;
    const iteration = screen.getByTestId('plan-iteration-select') as HTMLSelectElement;

    fireEvent.input(goal, {
      target: { value: 'Add per-tenant Postgres sharding to billing' },
    });
    fireEvent.change(iteration, { target: { value: 'auto' } });

    const submit = screen.getByTestId('plan-submit-button') as HTMLButtonElement;
    fireEvent.click(submit);

    await Promise.resolve();
    await Promise.resolve();

    expect(createTask).toHaveBeenCalledTimes(1);
    const body = createTask.mock.calls[0]![0] as Record<string, unknown>;
    expect(typeof body['prompt']).toBe('string');
    const prompt = body['prompt'] as string;
    // The /plan directive carries the iterations value and the inferred
    // output path; the goal text follows on the next line.
    expect(prompt.startsWith('/plan ')).toBe(true);
    expect(prompt).toContain('iterations=auto');
    expect(prompt).toContain(
      'output=milestones/per-tenant-postgres-sharding-billing.milestones.org',
    );
    expect(prompt).toContain('directory=milestones');
    expect(prompt).toContain('Add per-tenant Postgres sharding to billing');

    const executor = body['taskExecutor'] as Record<string, unknown>;
    expect(executor['engine']).toBe('agent-harbor');
    // The simpler architecture emits no special mode/bundle.
    expect(executor['mode']).toBeUndefined();
    expect(executor['iterativePlanning']).toBeUndefined();
    // Started from the WebUI, so the task declares the WebUI as its origin and
    // its feedback requests return there (Communication-Channels.md
    // § "Channel Symmetry").
    expect(body['origin']).toEqual({ channel: 'webui' });

    expect(navigateMock).toHaveBeenCalledWith('/tasks/session-abc');
  });

  it('threads a fixed iteration count through into the directive', async () => {
    render(() => <PlanPage />);
    const goal = screen.getByTestId('plan-goal-textarea') as HTMLTextAreaElement;
    const iteration = screen.getByTestId('plan-iteration-select') as HTMLSelectElement;

    fireEvent.input(goal, { target: { value: 'Add OAuth device flow' } });
    fireEvent.change(iteration, { target: { value: '3' } });

    fireEvent.click(screen.getByTestId('plan-submit-button'));

    await Promise.resolve();
    await Promise.resolve();

    const body = createTask.mock.calls[0]![0] as Record<string, unknown>;
    const prompt = body['prompt'] as string;
    expect(prompt).toContain('iterations=3');
  });

  it('threads related-spec free-text into the directive, deferring the multi-select picker', async () => {
    render(() => <PlanPage />);
    fireEvent.input(screen.getByTestId('plan-goal-textarea'), {
      target: { value: 'Add OAuth device flow' },
    });
    fireEvent.input(screen.getByTestId('plan-related-specs-textarea'), {
      target: { value: 'specs/Auth.md, specs/OAuth2.md' },
    });
    fireEvent.click(screen.getByTestId('plan-submit-button'));

    await Promise.resolve();
    await Promise.resolve();

    const body = createTask.mock.calls[0]![0] as Record<string, unknown>;
    const prompt = body['prompt'] as string;
    expect(prompt).toContain('related-specs=specs/Auth.md,specs/OAuth2.md');
  });

  it('refuses to submit when the goal is empty (only the template comments)', async () => {
    render(() => <PlanPage />);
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
