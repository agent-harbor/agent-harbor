// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Cross-language conformance runner (TypeScript side). Invoked by the Rust
// conformance test `test_hit_test_rust_and_ts_conformance_agree`:
//
//   node crates/ah-rest-api-contract/tests/hit_test_conformance_runner.ts <fixture.json>
//
// It loads the shared fixture, runs the REAL WebUI TypeScript hit-test
// implementation (webui/shared/src/lib/hit-test.ts), and prints the per-query
// results as JSON on stdout so the Rust test can assert both languages agree.
// Runs directly under Node's TypeScript type-stripping (Node >= 22.6); no build
// step or node_modules required.

import { readFileSync } from 'node:fs';
import {
  absLine,
  hitTestActivity,
  hitTestTerminal,
  type LinkSpan,
} from '../../../webui/shared/src/lib/hit-test.ts';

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

interface Fixture {
  spans: FixtureSpan[];
  queries: FixtureQuery[];
}

const fixturePath = process.argv[2];
if (!fixturePath) {
  console.error('usage: hit_test_conformance_runner.ts <fixture.json>');
  process.exit(2);
}

const fixture = JSON.parse(readFileSync(fixturePath, 'utf8')) as Fixture;

const spans: LinkSpan[] = fixture.spans.map(s => ({
  kind: s.kind,
  start: s.start,
  end: s.end,
  line: s.line,
  anchorByte: s.anchor_byte ?? 0,
  targets: (s.targets ?? []).map(path => ({ path })),
}));

const results = fixture.queries.map(q => {
  let span: LinkSpan | null = null;
  if (q.mode === 'terminal') {
    span = hitTestTerminal(spans, absLine(q.scroll_top ?? 0, q.screen_row ?? 0), q.col ?? 0);
  } else {
    span = hitTestActivity(spans, q.char ?? 0);
  }
  return span
    ? { hit: true, targets: span.targets.map(t => t.path) }
    : { hit: false, targets: [] as string[] };
});

process.stdout.write(JSON.stringify(results));
