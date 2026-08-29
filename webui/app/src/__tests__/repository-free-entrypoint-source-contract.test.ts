/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

import { describe, expect, it } from 'vitest';

const testSource = readFileSync(
  resolve(process.cwd(), 'src/components/layout/__tests__/footer-new-task-shortcut.test.tsx'),
  'utf8',
);

const testBlock = (name: string) => {
  const start = testSource.indexOf(`it('${name}'`);
  expect(start).toBeGreaterThanOrEqual(0);
  const next = testSource.indexOf("\n  it('", start + 1);
  return testSource.slice(start, next === -1 ? undefined : next);
};

describe('repository-free public entrypoint test contract', () => {
  it('keeps exact payload assertions on Ctrl, Cmd, and click independently', () => {
    expect(testSource).toContain('expect(request).toStrictEqual(canonicalRepositoryFreeDraft);');
    for (const name of [
      'test_footer_new_task_keyboard_shortcut_ctrl_n',
      'test_footer_new_task_keyboard_shortcut_cmd_n_mac',
      'creates the canonical repository-free draft from the public button',
    ]) {
      expect(testBlock(name)).toContain('expectCanonicalRepositoryFreeDraft(createDraft);');
    }
  });
});
