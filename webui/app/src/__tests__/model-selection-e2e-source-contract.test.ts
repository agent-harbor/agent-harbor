/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

import { describe, expect, it } from 'vitest';

const specPath = resolve(process.cwd(), '../e2e-tests/tests/model-selection-task-payload.spec.ts');

const readSource = () => readFileSync(specPath, 'utf8');

const readSetup = () => {
  const source = readSource();
  const setupStart = source.indexOf('test.beforeEach(');
  const cleanupStart = source.indexOf('test.afterEach(');

  expect(setupStart).toBeGreaterThanOrEqual(0);
  expect(cleanupStart).toBeGreaterThan(setupStart);
  return source.slice(setupStart, cleanupStart);
};

const readJourney = () => {
  const source = readSource();
  const journeyStart = source.indexOf(
    "test('e2e_model_dropdown_increment_reaches_exact_codex_task_post'",
  );

  expect(journeyStart).toBeGreaterThanOrEqual(0);
  return source.slice(journeyStart);
};

const requiredIndex = (source: string, needle: string, fromIndex = 0) => {
  const index = source.indexOf(needle, fromIndex);
  expect(index).toBeGreaterThanOrEqual(fromIndex);
  return index;
};

describe('model-selection browser setup contract', () => {
  it('creates one durable draft through the public New task interaction', () => {
    const setup = readSetup();

    expect(setup).toContain('test.beforeEach(async ({ page }) =>');
    expect(setup).not.toMatch(/\brequest\s*\.\s*post\s*\(\s*['"]\/api\/v1\/drafts/);
    expect(setup).toContain("await page.route('**/api/v1/drafts*'");
    expect(setup).toContain(
      "page.getByRole('button', { name: /^New draft task \\(.+\\+N\\)$/ }).click()",
    );
    expect(setup).toContain('expect(draftPostCount).toBe(1)');
    expect(setup).toContain('expect(createResponse.request().postDataJSON()).toEqual(');

    const navigateIndex = setup.indexOf("await page.goto('/'");
    const clickIndex = setup.indexOf("page.getByRole('button', { name: /^New draft task");
    const responseIndex = setup.indexOf('const createResponse = await draftCreateResponse');
    const cardinalityIndex = setup.indexOf('expect(draftPostCount).toBe(1)');
    const bodyIndex = setup.indexOf('expect(createResponse.request().postDataJSON()).toEqual(');

    expect(navigateIndex).toBeGreaterThanOrEqual(0);
    expect(clickIndex).toBeGreaterThan(navigateIndex);
    expect(responseIndex).toBeGreaterThan(clickIndex);
    expect(cardinalityIndex).toBeGreaterThan(responseIndex);
    expect(bodyIndex).toBeGreaterThan(cardinalityIndex);
  });

  it('holds the exact post-create collection refresh and proves its SSR ordinal', () => {
    const source = readSource();
    const setup = readSetup();

    expect(setup).toContain("route.request().method() === 'GET'");
    expect(setup).toContain("requestUrl.pathname === '/api/v1/drafts'");
    expect(setup).toContain('browserDraftGetCount += 1');
    expect(setup).toContain('draftPostCount === 1');
    expect(setup).toContain('resolveRefreshIntercepted();');
    expect(setup).toContain('await refreshRelease;');
    expect(setup).toContain('const response = await route.fetch();');
    expect(setup).toContain('await route.fulfill({ response });');
    expect(setup).toContain('await draftRefreshIntercepted;');
    expect(source).toContain('expect(browserDraftGetCount).toBe(2)');
    expect(setup.match(/route\.fetch\(\)/g)).toHaveLength(1);
    expect(setup.match(/route\.fulfill\(/g)).toHaveLength(1);
    expect(setup).not.toContain('route.abort(');

    const postGuardIndex = setup.indexOf('draftPostCount === 1');
    const interceptedIndex = setup.indexOf('resolveRefreshIntercepted();');
    const heldIndex = setup.indexOf('await refreshRelease;');
    const fetchIndex = setup.indexOf('const response = await route.fetch();');
    const fulfillIndex = setup.indexOf('await route.fulfill({ response });');
    const cardIndex = setup.indexOf(
      "const hydratedDraftCard = page.getByTestId('draft-task-card')",
    );
    const setupBoundaryIndex = setup.indexOf('await draftRefreshIntercepted;');

    expect(postGuardIndex).toBeGreaterThanOrEqual(0);
    expect(interceptedIndex).toBeGreaterThan(postGuardIndex);
    expect(heldIndex).toBeGreaterThan(interceptedIndex);
    expect(fetchIndex).toBeGreaterThan(heldIndex);
    expect(fulfillIndex).toBeGreaterThan(fetchIndex);
    expect(cardIndex).toBeGreaterThan(fulfillIndex);
    expect(setupBoundaryIndex).toBeGreaterThan(cardIndex);

    expect(source).not.toMatch(/waitForTimeout|test\.setTimeout|force:\s*true|\.first\(\)/);
  });

  it('requires same-ID replacement, exact retained nodes, and one observed selection save', () => {
    const source = readSource();
    const journey = readJourney();

    const replacementIndex = requiredIndex(
      journey,
      'const replacementResponse = await request.put(`/api/v1/drafts/${draftId}`',
    );
    const replacementStatusIndex = requiredIndex(
      journey,
      'expect(replacementResponse.status()).toBe(200)',
      replacementIndex,
    );
    const replacementIdIndex = requiredIndex(journey, 'id: draftId,', replacementStatusIndex);
    const replacementPromptIndex = requiredIndex(
      journey,
      'prompt: refreshedPrompt,',
      replacementIdIndex,
    );
    const releaseIndex = requiredIndex(journey, 'releaseDraftRefresh?.();', replacementPromptIndex);
    const completionIndex = requiredIndex(journey, 'await draftRefreshCompleted;', releaseIndex);
    const ordinalIndex = requiredIndex(
      journey,
      'expect(browserDraftGetCount).toBe(2);',
      completionIndex,
    );
    const freshValueIndex = requiredIndex(journey, ').toHaveValue(refreshedPrompt);', ordinalIndex);
    const cardIdentityIndex = requiredIndex(
      journey,
      'await draftCard.evaluate((current, original) => current === original, originalCard!)',
      freshValueIndex,
    );
    const selectorIdentityIndex = requiredIndex(
      journey,
      'await modelSelector.evaluate((current, original) => current === original, originalSelector!)',
      cardIdentityIndex,
    );
    const focusIndex = requiredIndex(
      journey,
      'await expect(modelInput).toBeFocused();',
      selectorIdentityIndex,
    );
    const expandedIndex = requiredIndex(
      journey,
      "await expect(modelInput).toHaveAttribute('aria-expanded', 'true');",
      focusIndex,
    );
    const visibleOptionIndex = requiredIndex(
      journey,
      'await expect(codexOption).toBeVisible();',
      expandedIndex,
    );
    const visibleIncrementIndex = requiredIndex(
      journey,
      'await expect(increment).toBeVisible();',
      visibleOptionIndex,
    );
    const listenerIndex = requiredIndex(
      journey,
      "page.on('request', recordSelectionUpdate);",
      visibleIncrementIndex,
    );
    const incrementIndex = requiredIndex(journey, 'await increment.click();', listenerIndex);
    const selectionResponseIndex = requiredIndex(
      journey,
      'expect((await selectionSaveResponse).status()).toBe(200);',
      incrementIndex,
    );
    const firstSingletonIndex = requiredIndex(
      journey,
      'expect(selectionUpdates).toEqual([expectedSelectionUpdate]);',
      selectionResponseIndex,
    );
    const exactTaskBodyIndex = requiredIndex(
      journey,
      'expect(request.postDataJSON()).toEqual(expectedTaskBody);',
      firstSingletonIndex,
    );
    const submitIndex = requiredIndex(journey, 'await submit.click();', exactTaskBodyIndex);
    const deletionIndex = requiredIndex(
      journey,
      'expect((await draftDeleteResponse).status()).toBe(204);',
      submitIndex,
    );
    const removedCardIndex = requiredIndex(
      journey,
      'await expect(draftCard).toHaveCount(0);',
      deletionIndex,
    );
    const finalSingletonIndex = journey.lastIndexOf(
      'expect(selectionUpdates).toEqual([expectedSelectionUpdate]);',
    );

    expect(finalSingletonIndex).toBeGreaterThan(removedCardIndex);
    expect(journey).toContain("agents: [{ type: 'codex', version: 'latest', instances: 1 }],");
    expect(journey).toContain("agents: [{ type: 'codex', version: 'latest' }],");
    expect(journey).toContain(
      "expect(`${requestUrl.pathname}${requestUrl.search}`).toBe('/api/v1/tasks');",
    );

    expect(source).not.toMatch(/\b(?:test|describe)\.(?:skip|fixme|only)\s*\(/);
    expect(source).not.toMatch(
      /selectOption\(|dispatchEvent\(|tomselect|tom-select|ts-control|ts-dropdown|control_input|input\[type=['"]hidden/i,
    );
  });
});
