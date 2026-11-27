/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Parity between the Electron intents mirror and the Rust resolver
 * (specs/Intents.md § Where the layer runs, "One resolver"; M9c deliverable 1).
 *
 * Mocks: none. The shared fixture is read from disk and every case is run
 * through the real parseIntent and decideIntent. The Rust side runs the same
 * fixture through its own resolver (crates/ah-intents/tests/fixture_table.rs).
 * A rule changed on one side and not the other fails one of the two suites.
 */

import { readFileSync } from 'fs';
import { fileURLToPath } from 'url';
import { test, expect } from '@playwright/test';
import {
  decideIntent,
  parseIntent,
  type IntentDecision,
  type IntentOrigin,
} from '../intent-resolver';

interface FixtureCase {
  name: string;
  url: string;
  origin: IntentOrigin;
  grant: boolean;
  sessionPopup: 'open' | 'ask';
  expect: { form?: string; parseRefusal?: string } & Partial<IntentDecision> & {
      confirmation?: string;
      reason?: string;
    };
}

const FIXTURE_PATH = fileURLToPath(
  new URL('../../../../crates/ah-intents/tests/fixtures/intent-links.json', import.meta.url),
);

const fixture: { schema: string; cases: FixtureCase[] } = JSON.parse(
  readFileSync(FIXTURE_PATH, 'utf8'),
);

test.describe('intents parity with the Rust resolver', () => {
  test('the fixture is the shared intents table', () => {
    expect(fixture.schema).toBe('ah.intents.v1');
    expect(fixture.cases.length).toBeGreaterThanOrEqual(100);
  });

  for (const c of fixture.cases) {
    test(c.name, () => {
      const parsed = parseIntent(c.url);
      if (c.expect.parseRefusal !== undefined) {
        expect(parsed).toEqual({ ok: false, refusal: c.expect.parseRefusal });
        return;
      }
      expect(parsed.ok, JSON.stringify(parsed)).toBe(true);
      if (!parsed.ok) return;
      expect(parsed.intent.form).toBe(c.expect.form);
      const { form: _form, ...decision } = c.expect;
      expect(
        decideIntent(parsed.intent, c.origin, c.grant, { sessionPopup: c.sessionPopup }),
      ).toEqual(decision);
    });
  }
});
