/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { existsSync, readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';

describe('local WebUI stylesheet security', () => {
  it('does not import remote font providers', () => {
    const css = readFileSync(resolve(process.cwd(), 'src/app.css'), 'utf8');

    expect(css).not.toMatch(/https?:\/\/fonts\.(googleapis|gstatic)\.com/);
    expect(css).not.toMatch(/@import\s+url\(['"]https?:\/\//);
  });

  it('bundles local @font-face files for Manrope and JetBrains Mono', () => {
    const css = readFileSync(resolve(process.cwd(), 'src/app.css'), 'utf8');
    const faceBlocks = [...css.matchAll(/@font-face\s*\{([^}]+)\}/g)].map(m => m[1] ?? '');

    for (const family of ['Manrope', 'JetBrains Mono']) {
      const matching = faceBlocks.filter(block =>
        new RegExp(`font-family:\\s*['"]?${family}['"]?\\s*;`).test(block),
      );
      expect(matching.length).toBeGreaterThan(0);
      for (const block of matching) {
        const urlMatch = /url\(['"](\/fonts\/[^'"]+)['"]\)/.exec(block);
        expect(urlMatch).not.toBeNull();
        const fontFile = resolve(process.cwd(), 'public', urlMatch![1]!.replace(/^\//, ''));
        expect(existsSync(fontFile)).toBe(true);
      }
    }
  });
});
