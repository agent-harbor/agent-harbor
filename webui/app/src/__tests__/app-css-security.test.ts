/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';

describe('local WebUI stylesheet security', () => {
  it('does not import remote font providers', () => {
    const css = readFileSync(resolve(process.cwd(), 'src/app.css'), 'utf8');

    expect(css).not.toMatch(/https?:\/\/fonts\.(googleapis|gstatic)\.com/);
    expect(css).not.toMatch(/@import\s+url\(['"]https?:\/\//);
  });
});
