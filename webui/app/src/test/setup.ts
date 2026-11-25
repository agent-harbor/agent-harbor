/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, beforeAll } from 'vitest';

// Setup for SolidJS testing
beforeAll(() => {
  // Any global test setup can go here
  // For example, mocking global APIs, setting up test utilities, etc.
});

// The sidebars' `ui.sidebar.*` settings (TOP-66) are saved in localStorage,
// which a test file's tests share: each test starts from the defaults.
afterEach(() => {
  try {
    globalThis.localStorage?.removeItem('ah.ui.sidebar.left');
    globalThis.localStorage?.removeItem('ah.ui.sidebar.right');
  } catch {
    /* no storage */
  }
});
