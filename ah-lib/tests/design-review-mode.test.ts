/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The rigid design loop stops refining a concept early only on a rendered
 * review that meets the threshold (`ah-lib/workflows/design/review.md`): a
 * reviewer that could not render the artifact falls back to static checks,
 * says `"mode": "static"`, and its score informs the next round without ending
 * refinement.
 */

import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

// The loop's sessions are not exercised here; only its reading of a review is.
vi.mock('@agent-harbor/sdk', () => ({ sdk: {} }));

const { readReview, reviewEndsRefinement } = await import('../loops/rigid/design.js');

let conceptDir = '';

beforeEach(() => {
  conceptDir = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-design-review-mode-'));
});

afterEach(() => {
  fs.rmSync(conceptDir, { recursive: true, force: true });
});

function review(body: Record<string, unknown>) {
  fs.writeFileSync(path.join(conceptDir, 'review.json'), JSON.stringify(body));
  const read = readReview(conceptDir);
  expect(read).toBeDefined();
  return read!;
}

describe('rigid design loop: review mode', () => {
  it('a rendered review that meets the threshold ends refinement', () => {
    const read = review({ mode: 'rendered', score: 10, findings: [] });
    expect(read.mode).toBe('rendered');
    expect(reviewEndsRefinement(read, 10)).toBe(true);
  });

  it('a static review that meets the threshold does not end refinement', () => {
    const read = review({ mode: 'static', score: 10, findings: ['static checks only'] });
    expect(read.mode).toBe('static');
    expect(reviewEndsRefinement(read, 10)).toBe(false);
  });

  it('a review that does not say it rendered counts as static', () => {
    const read = review({ score: 10, findings: [] });
    expect(read.mode).toBe('static');
    expect(reviewEndsRefinement(read, 10)).toBe(false);
  });

  it('a rendered review below the threshold does not end refinement', () => {
    expect(reviewEndsRefinement(review({ mode: 'rendered', score: 9, findings: ['x'] }), 10)).toBe(
      false,
    );
  });
});
