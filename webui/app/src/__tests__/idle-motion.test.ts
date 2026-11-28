/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PLB-AREQ9: no infinite animation runs on an idle page. The dashboard's pulse,
 * ping and bounce markers repeat forever through Tailwind's utilities, and that
 * kept the renderer busy while idle. `app.css` caps them to a few cycles.
 *
 * These read the real stylesheet: the browser's computed animation is measured by
 * the Playwright perf test (milestone M3), which needs a running hub.
 */

import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';

const css = readFileSync(join(__dirname, '..', 'app.css'), 'utf8');

/** The declaration block of the first rule whose selector is exactly `selector`. */
function ruleBody(selector: string): string | undefined {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  return css.match(new RegExp(`(?:^|\\})\\s*${escaped}\\s*\\{([^}]*)\\}`, 'm'))?.[1];
}

describe('idle motion (PLB-AREQ9)', () => {
  it('plb_areq9_pulse_ping_and_bounce_run_a_finite_number_of_cycles', () => {
    const body = ruleBody(
      ':is(.animate-pulse, .animate-ping, .animate-bounce):not(.motion-running)',
    );
    expect(body, 'a rule that caps the Tailwind motion utilities').toBeDefined();
    const count = body!.match(/animation-iteration-count:\s*(\d+)/);
    expect(count, 'a finite iteration count').not.toBeNull();
    expect(Number(count![1])).toBe(3);
  });

  it('plb_areq9_no_stylesheet_rule_makes_these_markers_infinite', () => {
    // A rule that sets `infinite` for a motion utility would undo the cap above.
    expect(css).not.toMatch(/\.animate-(pulse|ping|bounce)[^{]*\{[^}]*infinite/);
  });

  it('plb_areq9_reduced_motion_still_runs_each_motion_once', () => {
    expect(css).toMatch(
      /@media \(prefers-reduced-motion: reduce\)\s*\{\s*\*,[\s\S]*?animation-iteration-count:\s*1\s*!important/,
    );
  });
});

describe('running agents keep their pulse (PLB-AREQ9)', () => {
  it('plb_areq9_the_running_marker_is_exempt_from_the_cap', () => {
    expect(css).toContain(':not(.motion-running)');
  });
});
