/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The OS confirmation's timing rules (M9e; specs/Intents.md § Deciding,
 * "Asking") against the shared fixture
 * crates/ah-intents/tests/fixtures/os-confirmation-timing.json, which the Rust
 * gate's test (crates/ah-intents/tests/confirm_timing_fixture.rs) reads too.
 *
 * No fake clock in the timed tests below: the 60 s close is the behaviour
 * under test, so it runs on the real timer. The test takes about a minute.
 */

import { test, expect } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import {
  ANSWER_TIMEOUT_MS,
  ARMING_DELAY_MS,
  OsConfirmationGate,
  askOsConfirmation,
  classifyAnswer,
  type DialogAnswer,
} from '../session-intent-confirm';

const FIXTURE_PATH = fileURLToPath(
  new URL(
    '../../../../crates/ah-intents/tests/fixtures/os-confirmation-timing.json',
    import.meta.url,
  ),
);

interface TimingCase {
  name: string;
  answer: DialogAnswer;
  shown_ms: number;
  answered_ms: number;
  expect: string;
}

const fixture: {
  schema: string;
  arming_delay_ms: number;
  answer_timeout_ms: number;
  cases: TimingCase[];
} = JSON.parse(readFileSync(FIXTURE_PATH, 'utf8'));

test.describe('the shared timing table', () => {
  test('states the constants this module uses', () => {
    expect(fixture.schema).toBe('ah.intents.confirm-timing.v1');
    expect(fixture.arming_delay_ms).toBe(ARMING_DELAY_MS);
    expect(fixture.answer_timeout_ms).toBe(ANSWER_TIMEOUT_MS);
  });

  for (const row of fixture.cases) {
    test(row.name, () => {
      const outcome = classifyAnswer(row.answer, row.shown_ms, row.answered_ms);
      expect(outcome).toBe(row.expect);
    });
  }
});

test.describe('the real clock', () => {
  test('a confirm after the arming delay runs the intent', async () => {
    const gate = new OsConfirmationGate();
    const outcome = await askOsConfirmation(gate, Date.now, async () => {
      await new Promise(resolve => setTimeout(resolve, ARMING_DELAY_MS + 100));
      return 'confirm';
    });
    expect(outcome).toBe('confirmed');
  });

  test('a confirm given at once is refused', async () => {
    const gate = new OsConfirmationGate();
    const outcome = await askOsConfirmation(gate, Date.now, async () => 'confirm');
    expect(outcome).toBe('refused-early');
  });

  test('an unanswered dialog is closed at 60 s, and its intent is not run', async () => {
    test.setTimeout(ANSWER_TIMEOUT_MS + 30_000);
    const gate = new OsConfirmationGate();
    let closedBySignal = false;
    const started = Date.now();
    const outcome = await askOsConfirmation(
      gate,
      Date.now,
      signal =>
        new Promise<DialogAnswer>(resolve => {
          // Stands for the dialog: it stays open until its signal fires, and
          // the abort is what closes it at the timeout.
          signal.addEventListener(
            'abort',
            () => {
              closedBySignal = true;
              resolve('cancel');
            },
            { once: true },
          );
        }),
    );
    const elapsed = Date.now() - started;
    expect(closedBySignal).toBe(true);
    expect(outcome).toBe('timed-out');
    expect(elapsed).toBeGreaterThanOrEqual(ANSWER_TIMEOUT_MS - 5);
    expect(elapsed).toBeLessThan(ANSWER_TIMEOUT_MS + 10_000);
    expect(gate.isOpen(Date.now())).toBe(false);
  });
});
