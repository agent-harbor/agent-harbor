/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The UI kit's guards on their own (`just test-ui-kit`): the foundation's
 * tests (src/__tests__/ui-kit-foundation.test.ts), the Extension Page Kit's
 * (src/__tests__/extension-kit.test.ts) and the feedback kit's, which read
 * the same bridge, and the themes' contrast rules
 * (src/__tests__/theme-contrast.test.ts, Themes.md THM-6), whose status
 * chips share the kit's tint. They are plain Node tests over files and
 * jsdom, so this config has none of the app config's plugins and no global
 * setup (that one records interactive sessions first, minutes of work these
 * tests never use). The full suite (vitest.config.ts) runs them too.
 */

import { resolve } from 'node:path';

import { defineConfig } from 'vitest/config';

import { sourceAliases } from './source-aliases';

export default defineConfig({
  resolve: {
    // The app's `~` (theme-contrast imports the large-screen substitutes).
    alias: [
      { find: /^~\//, replacement: `${resolve(__dirname, 'src')}/` },
      ...sourceAliases(__dirname),
    ],
  },
  test: {
    environment: 'node',
    include: [
      'src/__tests__/ui-kit-foundation.test.ts',
      'src/__tests__/extension-kit.test.ts',
      'src/__tests__/feedback-kit.test.ts',
      'src/__tests__/question-kit.test.ts',
      'src/__tests__/first-party-plugins-kit.test.ts',
      'src/__tests__/theme-contrast.test.ts',
    ],
    testTimeout: 60_000,
  },
});
