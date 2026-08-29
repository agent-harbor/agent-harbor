/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

import { describe, expect, it } from 'vitest';

const specPath = resolve(process.cwd(), '../e2e-tests/tests/model-selection-task-payload.spec.ts');

const readSetup = () => {
  const source = readFileSync(specPath, 'utf8');
  const setupStart = source.indexOf('test.beforeEach(');
  const cleanupStart = source.indexOf('test.afterEach(');

  expect(setupStart).toBeGreaterThanOrEqual(0);
  expect(cleanupStart).toBeGreaterThan(setupStart);
  return source.slice(setupStart, cleanupStart);
};

describe('model-selection browser setup contract', () => {
  it('creates one durable draft through the public New task interaction', () => {
    const setup = readSetup();

    expect(setup).toContain('test.beforeEach(async ({ page }) =>');
    expect(setup).not.toMatch(/\brequest\s*\.\s*post\s*\(\s*['"]\/api\/v1\/drafts/);
    expect(setup).toContain("await page.route('**/api/v1/drafts'");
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
});
