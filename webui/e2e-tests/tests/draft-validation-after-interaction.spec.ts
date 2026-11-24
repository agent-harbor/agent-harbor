/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The New Task form shows no validation messages until the user interacts
 * with it or tries to launch it (specs/WebUI-PRD.md "Task Entry Card").
 */

import { expect, test, type APIRequestContext } from '@playwright/test';

/** Persist an empty draft (no prompt, no models): it cannot launch. */
async function createEmptyDraft(request: APIRequestContext): Promise<string> {
  const createResponse = await request.post('/api/v1/drafts', {
    data: {
      prompt: '',
      repo: { mode: 'none' },
      agents: [],
      runtime: { type: 'local' },
      delivery: { mode: 'patch' },
    },
  });
  expect(createResponse.status()).toBe(200);
  const created = (await createResponse.json()) as { id?: unknown };
  if (typeof created.id !== 'string' || created.id.length === 0) {
    throw new Error('Draft POST returned no draft id');
  }
  return created.id;
}

test.describe('Draft validation after interaction', () => {
  let draftIds: string[] = [];
  let draftId: string;

  test.beforeEach(async ({ page, request }) => {
    draftIds = [];
    // The card is restored from the server's draft store, as after a reload.
    draftId = await createEmptyDraft(request);
    draftIds.push(draftId);

    await page.goto('/dashboard', { waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 15_000,
    });
    await expect(page.locator(`#draft-task-${draftId}`)).toHaveCount(1, { timeout: 15_000 });
  });

  test.afterEach(async ({ request }) => {
    for (const id of draftIds) {
      await request.delete(`/api/v1/drafts/${id}`);
    }
  });

  test('e2e_untouched_draft_shows_no_validation_until_launch_attempt', async ({ page }) => {
    const draftCard = page.locator(`#draft-task-${draftId}`);
    const prompt = draftCard.getByRole('textbox', { name: 'Task description', exact: true });
    await expect(prompt).toHaveValue('');

    // Untouched: the form is incomplete but not in error.
    await expect(draftCard.getByTestId('validation-errors')).toHaveCount(0);
    await expect(draftCard.getByText('Prompt is required', { exact: true })).toHaveCount(0);
    await expect(draftCard.getByText('Select at least one model', { exact: true })).toHaveCount(0);

    // Focusing the prompt is not an edit.
    await prompt.focus();
    await expect(draftCard.getByTestId('validation-errors')).toHaveCount(0);

    // Enter launches; on an incomplete form it explains what is missing.
    await prompt.press('Enter');
    await expect(draftCard.getByText('Prompt is required', { exact: true })).toBeVisible();
    await expect(draftCard.getByText('Select at least one model', { exact: true })).toBeVisible();
    await expect(prompt).toHaveValue('');
  });
  test('e2e_clearing_a_typed_prompt_reveals_validation', async ({ page }) => {
    const draftCard = page.locator(`#draft-task-${draftId}`);
    const prompt = draftCard.getByRole('textbox', { name: 'Task description', exact: true });

    await prompt.fill('Fix the flaky test');
    // An edit reveals every requirement still unmet, so the disabled Go
    // button has its reason beside it.
    await expect(draftCard.getByText('Select at least one model', { exact: true })).toBeVisible();
    await expect(draftCard.getByText('Prompt is required', { exact: true })).toHaveCount(0);

    await prompt.fill('');
    await expect(draftCard.getByText('Prompt is required', { exact: true })).toBeVisible();
    await expect(draftCard.getByText('Select at least one model', { exact: true })).toBeVisible();
  });

  test('e2e_validation_state_survives_later_edits_and_saves', async ({ page }) => {
    const draftCard = page.locator(`#draft-task-${draftId}`);
    const prompt = draftCard.getByRole('textbox', { name: 'Task description', exact: true });

    await prompt.press('Enter');
    await expect(draftCard.getByText('Select at least one model', { exact: true })).toBeVisible();

    // The autosave that follows replaces this draft in the store; the card
    // must keep explaining what is still missing, not reset to untouched.
    await prompt.pressSequentially('Refactor the parser');
    await expect
      .poll(async () => {
        const response = await page.request.get(`/api/v1/drafts/${draftId}`);
        return ((await response.json()) as { prompt?: unknown }).prompt;
      })
      .toBe('Refactor the parser');
    await expect(draftCard.getByText('Prompt is required', { exact: true })).toHaveCount(0);
    await expect(draftCard.getByText('Select at least one model', { exact: true })).toBeVisible();
  });

  test('e2e_each_draft_tracks_its_own_interaction', async ({ page, request }) => {
    const otherDraftId = await createEmptyDraft(request);
    draftIds.push(otherDraftId);
    await page.reload({ waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 15_000,
    });
    const draftCard = page.locator(`#draft-task-${draftId}`);
    const otherCard = page.locator(`#draft-task-${otherDraftId}`);
    await expect(otherCard).toHaveCount(1, { timeout: 15_000 });

    // A reload restores both invalid drafts quietly.
    await expect(draftCard.getByTestId('validation-errors')).toHaveCount(0);
    await expect(otherCard.getByTestId('validation-errors')).toHaveCount(0);

    await draftCard.getByRole('textbox', { name: 'Task description', exact: true }).press('Enter');
    await expect(draftCard.getByText('Prompt is required', { exact: true })).toBeVisible();
    await expect(otherCard.getByTestId('validation-errors')).toHaveCount(0);
  });
});
