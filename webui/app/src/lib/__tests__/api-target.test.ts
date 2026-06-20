/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';
import { DEFAULT_API_TARGET, resolveServerApiTarget } from '../api-target';

describe('resolveServerApiTarget', () => {
  it('uses SSR_SERVER_URL for the dev proxy when API_SERVER_URL is not set', () => {
    expect(resolveServerApiTarget({ SSR_SERVER_URL: 'http://127.0.0.1:32883' })).toBe(
      'http://127.0.0.1:32883',
    );
  });

  it('lets API_SERVER_URL explicitly override SSR_SERVER_URL', () => {
    expect(
      resolveServerApiTarget({
        API_SERVER_URL: 'http://127.0.0.1:4000',
        SSR_SERVER_URL: 'http://127.0.0.1:32883',
      }),
    ).toBe('http://127.0.0.1:4000');
  });

  it('normalizes surrounding whitespace and trailing slashes', () => {
    expect(resolveServerApiTarget({ SSR_SERVER_URL: '  http://127.0.0.1:32883///  ' })).toBe(
      'http://127.0.0.1:32883',
    );
  });

  it('falls back to the local mock API target', () => {
    expect(resolveServerApiTarget({})).toBe(DEFAULT_API_TARGET);
  });
});
