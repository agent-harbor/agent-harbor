// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { describe, it, expect } from 'vitest';

import { SPAN_ACTIVITY, SPAN_TERMINAL, type LinkSpan } from './hit-test.js';
import {
  linkifyActivityText,
  hasActivityLinks,
  normalizeLinkSpans,
  type LinkSpanWire,
} from './linkify.js';

function activitySpan(start: number, end: number, paths: string[]): LinkSpan {
  return {
    kind: SPAN_ACTIVITY,
    start,
    end,
    line: null,
    targets: paths.map(path => ({ path })),
  };
}

describe('linkifyActivityText', () => {
  it('segments a single linked path out of surrounding plain text', () => {
    const text = 'Edited src/foo.rs now';
    const start = text.indexOf('src/foo.rs');
    const segments = linkifyActivityText(text, [activitySpan(start, start + 10, ['src/foo.rs'])]);
    expect(segments.map(s => s.text).join('')).toBe(text);
    const linked = segments.filter(s => s.span);
    expect(linked).toHaveLength(1);
    expect(linked[0]!.text).toBe('src/foo.rs');
  });

  it('does not linkify a span with zero targets (no-target text is inert)', () => {
    const text = 'nothing here foo.rs';
    const start = text.indexOf('foo.rs');
    const segments = linkifyActivityText(text, [activitySpan(start, start + 6, [])]);
    expect(segments.some(s => s.span)).toBe(false);
    expect(hasActivityLinks(text, [activitySpan(start, start + 6, [])])).toBe(false);
  });

  it('keeps all candidates for a multi-target (ambiguous) span', () => {
    const text = 'see mod.rs';
    const start = text.indexOf('mod.rs');
    const span = activitySpan(start, start + 6, ['a/mod.rs', 'b/mod.rs']);
    const linked = linkifyActivityText(text, [span]).filter(s => s.span);
    expect(linked).toHaveLength(1);
    expect(linked[0]!.span!.targets).toHaveLength(2);
  });

  it('ignores terminal spans and out-of-range spans', () => {
    const text = 'abc';
    const terminal: LinkSpan = {
      kind: SPAN_TERMINAL,
      start: 0,
      end: 3,
      line: 1,
      targets: [{ path: 'x' }],
    };
    expect(hasActivityLinks(text, [terminal])).toBe(false);
    expect(hasActivityLinks(text, [activitySpan(0, 99, ['x'])])).toBe(false);
  });

  it('normalizes snake_case wire spans into camelCase', () => {
    const wire: LinkSpanWire[] = [
      {
        kind: 0,
        start: 2,
        end: 8,
        line: null,
        anchor_byte: 5,
        targets: [
          { path: 'src/x.rs', exists: true, is_dir: false, modified_in_session: true, line: 3 },
        ],
      },
    ];
    const [span] = normalizeLinkSpans(wire);
    expect(span!.anchorByte).toBe(5);
    expect(span!.targets[0]!.modifiedInSession).toBe(true);
    expect(span!.targets[0]!.line).toBe(3);
  });
});
