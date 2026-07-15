// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import { absLine, hitTestActivity, hitTestTerminal, resolutionOf, type LinkSpan } from './hit-test';

const here = dirname(fileURLToPath(import.meta.url));
// webui/shared/src/lib -> repo root -> shared fixtures.
const fixturePath = resolve(
  here,
  '../../../../crates/ah-rest-api-contract/tests/fixtures/hit_test_conformance.json',
);

interface FixtureSpan {
  kind: number;
  start: number;
  end: number;
  line: number | null;
  anchor_byte?: number;
  targets: string[];
}
interface FixtureQuery {
  mode: 'terminal' | 'activity';
  scroll_top?: number;
  screen_row?: number;
  col?: number;
  char?: number;
}
interface Expected {
  hit: boolean;
  targets: string[];
}
interface Fixture {
  spans: FixtureSpan[];
  queries: FixtureQuery[];
  expected: Expected[];
}

function loadFixture(): Fixture {
  return JSON.parse(readFileSync(fixturePath, 'utf8')) as Fixture;
}

function toSpans(fixture: Fixture): LinkSpan[] {
  return fixture.spans.map(s => ({
    kind: s.kind,
    start: s.start,
    end: s.end,
    line: s.line,
    anchorByte: s.anchor_byte ?? 0,
    targets: (s.targets ?? []).map(path => ({ path })),
  }));
}

describe('hit-test (TypeScript) conformance', () => {
  it('matches the shared fixture expected results across scroll offsets', () => {
    const fixture = loadFixture();
    const spans = toSpans(fixture);

    fixture.queries.forEach((q, i) => {
      const span =
        q.mode === 'terminal'
          ? hitTestTerminal(spans, absLine(q.scroll_top ?? 0, q.screen_row ?? 0), q.col ?? 0)
          : hitTestActivity(spans, q.char ?? 0);
      const got = span
        ? { hit: true, targets: span.targets.map(t => t.path) }
        : { hit: false, targets: [] as string[] };
      expect(got, `query ${i} (${JSON.stringify(q)})`).toEqual(fixture.expected[i]);
    });
  });

  it('classifies resolution outcomes', () => {
    expect(resolutionOf(0)).toBe('none');
    expect(resolutionOf(1)).toBe('unique');
    expect(resolutionOf(3)).toBe('ambiguous');
  });
});
