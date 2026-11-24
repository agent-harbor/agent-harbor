/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's production changes service reads the server only: a route
 * the server lacks is the sidebar's error, never the in-memory stand-in's
 * AREQs (WTA-AREQ10: the stand-in is injected by Storybook and the tests).
 */

import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

import { describe, expect, it, vi } from 'vitest';

const listAreqs = vi.fn(() => Promise.reject(new Error('GET /api/v1/areqs: 404')));
vi.mock('../../../components/changes-sidebar/changes-client', () => ({
  createLiveChangesApi: () => ({ listAreqs }),
}));

import { createHomeChangesApi } from '../changes-slot';

describe('createHomeChangesApi', () => {
  it('reads the server, and a missing route is an error, not mock AREQs', async () => {
    const api = createHomeChangesApi({ read: async () => '' });
    await expect(api.listAreqs()).rejects.toThrow('404');
    expect(listAreqs).toHaveBeenCalledTimes(1);
    expect(api.milestoneReviews).toBeTypeOf('function');
  });

  it('does not build the in-memory stand-in in production', () => {
    const source = readFileSync(resolve(__dirname, '../changes-slot.ts'), 'utf8');
    expect(source).not.toMatch(/changes-mock|stand-ins\//);
  });
});
