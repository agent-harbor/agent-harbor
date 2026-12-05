/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Design-System.md, "Motion": the operator (2026-11-25), "The use of
 * animations should be controlled by a configuraton value everywhere", and
 * "We can also have a knob for animation speed I guess". app.css's motion
 * tokens multiply by the root's `--motion-scale` (`ui.motionSpeed`) and are 0
 * under `data-motion='off'` (`ui.motion`), where one rule also stops every
 * other animation, transition and smooth scroll; Tailwind's motion utilities
 * read the tokens.
 */

import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';

import { MOTION_EASE_OUT, MOTION_MS } from '@agent-harbor/webui-shared/lib/motion';

const css = readFileSync(join(__dirname, '..', 'app.css'), 'utf8');

/** The declarations of the first rule whose selector is exactly `selector`. */
function declarations(selector: string): Map<string, string> {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const body = css.match(new RegExp(`(?:^|\\}|\\*/)\\s*${escaped}\\s*\\{([^}]*)\\}`, 'm'))?.[1];
  expect(body, `a rule for ${selector}`).toBeDefined();
  const out = new Map<string, string>();
  for (const m of body!.matchAll(/(--[\w-]+|[a-z-]+)\s*:\s*([^;]+);/g))
    out.set(m[1]!, m[2]!.trim());
  return out;
}

const DURATIONS = [
  '--motion-duration-fast',
  '--motion-duration-base',
  '--motion-duration-slow',
  '--motion-duration-cycle',
];

describe('motion tokens (Design-System.md, "Motion")', () => {
  it('every duration token is its base times --motion-scale (the speed)', () => {
    const root = declarations(':root');
    expect(root.get('--motion-scale')).toBe('1');
    for (const token of DURATIONS) {
      expect(root.get(token), token).toMatch(/^calc\(\d*\.?\d+m?s \* var\(--motion-scale\)\)$/);
    }
    for (const ease of ['--motion-ease-standard', '--motion-ease-out', '--motion-ease-in']) {
      expect(root.get(ease), ease).toMatch(/^cubic-bezier\(/);
    }
  });

  it('motion off makes every duration token 0, whatever the speed', () => {
    const off = declarations(":root[data-motion='off']");
    for (const token of DURATIONS) expect(off.get(token), token).toBe('0s');
    expect(off.has('--motion-scale')).toBe(false);
  });

  it('motion off stops every animation, transition and smooth scroll', () => {
    const off = declarations(
      ":root[data-motion='off'] *,\n:root[data-motion='off'] *::before,\n:root[data-motion='off'] *::after",
    );
    expect(off.get('animation-duration')).toBe('0s !important');
    expect(off.get('animation-iteration-count')).toBe('1 !important');
    expect(off.get('transition-duration')).toBe('0s !important');
    expect(off.get('scroll-behavior')).toBe('auto !important');
  });

  it("Tailwind's transition, duration, ease and animate utilities read the tokens", () => {
    const theme = css.match(/@theme\s*\{([\s\S]*?)\n\}/)?.[1] ?? '';
    expect(theme).toContain('--default-transition-duration: var(--motion-duration-fast);');
    for (const step of ['fast', 'base', 'slow']) {
      expect(theme).toContain(`--transition-duration-${step}: var(--motion-duration-${step});`);
    }
    for (const name of ['spin', 'ping', 'pulse', 'bounce']) {
      expect(theme).toMatch(
        new RegExp(`--animate-${name}: ${name} [^;]*var\\(--motion-duration-cycle\\)`),
      );
    }
  });

  it('a question row grows at the fast token (feedback.md FB-27)', () => {
    // The operator (2026-11-25): "The default speed for expanding
    // questions/feedback-requests should be higher".
    expect(declarations('.question-expand').get('transition')).toBe(
      'grid-template-rows var(--motion-duration-fast) var(--motion-ease-standard)',
    );
  });

  it("script-driven motion's constants are the tokens' (lib/motion.ts MOTION_MS, MOTION_EASE_OUT)", () => {
    const root = declarations(':root');
    for (const [step, ms] of Object.entries(MOTION_MS)) {
      expect(root.get(`--motion-duration-${step}`)).toBe(`calc(${ms}ms * var(--motion-scale))`);
    }
    expect(root.get('--motion-ease-out')).toBe(MOTION_EASE_OUT);
  });

  it('no stylesheet reads prefers-reduced-motion itself: data-motion is the one switch', () => {
    expect(css).not.toMatch(/@media\s*\(prefers-reduced-motion/);
    expect(css).not.toContain('.reduce-motion');
  });
});
