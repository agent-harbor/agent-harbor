/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * R26 (issues/2026-11-05-webui-terminal-keystroke-to-echo-latency.org): the
 * task page's infinite CSS animations (the status dot's `animate-pulse`, the
 * timeline marker's `animate-ping`) delay terminal echo by about 25 ms. While
 * the Terminal view is shown they must not run.
 *
 * The page root carries `data-center-view`, and one rule in `app.css` stops the
 * infinite animations under `data-center-view="terminal"`. This test reads the
 * real stylesheet; the echo latency itself is measured by the bench named in
 * the issue, which needs a browser.
 */

import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';

const css = readFileSync(join(__dirname, '..', 'app.css'), 'utf8');

describe('terminal view and infinite animations (R26)', () => {
  it('r26_css_stops_the_infinite_animations_while_the_terminal_view_is_shown', () => {
    const rule = css.match(/\[data-center-view=['"]terminal['"]\]\s*:is\(([^)]*)\)\s*\{([^}]*)\}/);
    expect(rule, 'a rule scoped to data-center-view="terminal"').not.toBeNull();
    const selectors = rule![1]!;
    for (const animation of ['.animate-pulse', '.animate-ping', '.animate-bounce']) {
      expect(selectors).toContain(animation);
    }
    expect(rule![2]).toMatch(/animation:\s*none/);
  });

  it('r26_the_rule_does_not_apply_in_the_activity_view', () => {
    // Scoped by the attribute value, so Activity keeps its animations.
    expect(css).not.toMatch(/\.animate-pulse\s*\{[^}]*animation:\s*none/);
  });
});
