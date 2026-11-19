/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';

const read = (path: string) => readFileSync(join(__dirname, path), 'utf8');

describe('the prose cards read at a measure (the operator, 2026-11-19)', () => {
  it('the theme has the measure as a token, in ch', () => {
    const css = read('../../../app.css');
    const measure = /--measure-prose:\s*(\d+)ch;/.exec(css);
    expect(measure).not.toBeNull();
    // About 66 characters a line: within 45 to 75, and under WCAG 1.4.8's 80.
    const ch = Number(measure![1]);
    expect(ch).toBeGreaterThanOrEqual(45);
    expect(ch).toBeLessThanOrEqual(75);
    expect(css).toMatch(/\.prose-card-grid\s*\{[^}]*var\(--measure-prose\)/);
    expect(css).toMatch(/\.prose-measure\s*\{\s*max-width:\s*var\(--measure-prose\)/);
  });

  it('the requirement, spec and implementation cards use it; tests and code do not', () => {
    const sidebar = read('../ChangesSidebar.tsx');
    expect(sidebar.match(/class=\{PROSE_CARD_GRID\}/g)).toHaveLength(4);
    const tests = sidebar.slice(sidebar.indexOf('function TestsByMilestone'));
    expect(tests.slice(0, tests.indexOf('\nfunction ', 1))).not.toContain('PROSE_CARD_GRID');
    expect(read('../AreqCard.tsx').match(/prose-measure/g)).toHaveLength(2);
  });
});
