/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's changes sidebar reads the server where it has the routes:
 * the AREQ ledger (`/api/v1/areqs`, ux-ledger), the branch changes
 * (`/api/v1/manager/changes`, ux-changes) and the Manager's conversations
 * (`/api/v1/manager/conversations`, where comments go) are probed separately, a group
 * whose route answers uses the REST client, the other ux-changes' mock, and
 * the page is told which group is mock. An explicit `?mock=` still decides.
 */

import { describe, expect, it, vi } from 'vitest';

import type { ChangesApi } from '../../../components/changes-sidebar/changes-api';
import { createProbedChangesApi, routeIsPresent } from '../changes-slot';

function fakeApi(tag: string): ChangesApi {
  const value = (method: string) => vi.fn(async () => `${tag}:${method}` as never);
  return {
    listAreqs: value('listAreqs'),
    approveAreq: value('approveAreq'),
    rejectAreq: value('rejectAreq'),
    rewordAreq: value('rewordAreq'),
    managerChanges: value('managerChanges'),
    sessionChanges: value('sessionChanges'),
    needsYou: value('needsYou'),
    sendToManager: value('sendToManager'),
  };
}

describe('createProbedChangesApi', () => {
  it('uses the server for AREQs and the mock for branch changes when only the ledger answers', async () => {
    const api = createProbedChangesApi({
      http: fakeApi('http'),
      mock: () => fakeApi('mock'),
      probe: async path => path === '/api/v1/areqs',
    });
    expect(await api.listAreqs()).toBe('http:listAreqs');
    expect(await api.approveAreq('k')).toBe('http:approveAreq');
    expect(await api.managerChanges()).toBe('mock:managerChanges');
    expect(await api.needsYou({ kind: 'manager' })).toBe('mock:needsYou');
    expect(await api.sendToManager!({ text: 'x' })).toBe('mock:sendToManager');
    expect(api.mocked()).toEqual(['changes (branches, needs you)', 'comments to the Manager']);
  });

  it('uses the server for everything when both answer, and says nothing is mock', async () => {
    const api = createProbedChangesApi({
      http: fakeApi('http'),
      mock: () => fakeApi('mock'),
      probe: async () => true,
    });
    expect(await api.sessionChanges('s')).toBe('http:sessionChanges');
    expect(await api.rewordAreq('k', {})).toBe('http:rewordAreq');
    expect(await api.sendToManager!({ text: 'x' })).toBe('http:sendToManager');
    expect(api.mocked()).toEqual([]);
  });

  it('reports both groups as mock when neither route answers', async () => {
    const api = createProbedChangesApi({
      http: fakeApi('http'),
      mock: () => fakeApi('mock'),
      probe: async () => false,
    });
    expect(await api.listAreqs()).toBe('mock:listAreqs');
    expect(api.mocked()).toEqual([
      'AREQs',
      'changes (branches, needs you)',
      'comments to the Manager',
    ]);
  });

  it('sends a comment to the server when it has the conversations, even with a mock ledger', async () => {
    const api = createProbedChangesApi({
      http: fakeApi('http'),
      mock: () => fakeApi('mock'),
      probe: async path => path === '/api/v1/manager/conversations',
    });
    expect(await api.listAreqs()).toBe('mock:listAreqs');
    expect(await api.sendToManager!({ text: 'x' })).toBe('http:sendToManager');
    expect(api.mocked()).toEqual(['AREQs', 'changes (branches, needs you)']);
  });

  it('keeps a comment off the server when the server lacks the conversations, even with a real ledger', async () => {
    const api = createProbedChangesApi({
      http: fakeApi('http'),
      mock: () => fakeApi('mock'),
      probe: async path => path !== '/api/v1/manager/conversations',
    });
    expect(await api.listAreqs()).toBe('http:listAreqs');
    expect(await api.sendToManager!({ text: 'x' })).toBe('mock:sendToManager');
    expect(api.mocked()).toEqual(['comments to the Manager']);
  });

  it('keeps the server for a group whose probe failed, so a passing outage never shows mock AREQs', async () => {
    const api = createProbedChangesApi({
      http: fakeApi('http'),
      mock: () => fakeApi('mock'),
      probe: () => Promise.reject(new TypeError('Failed to fetch')),
    });
    expect(await api.listAreqs()).toBe('http:listAreqs');
    expect(api.mocked()).toEqual([]);
  });
});

describe('routeIsPresent', () => {
  const answer = (status: number) => async () => new Response('{}', { status });
  it('takes only a missing-route answer as absent', async () => {
    expect(await routeIsPresent('/api/v1/areqs', answer(404))).toBe(false);
    expect(await routeIsPresent('/api/v1/areqs', answer(405))).toBe(false);
    expect(await routeIsPresent('/api/v1/areqs', answer(501))).toBe(false);
    expect(await routeIsPresent('/api/v1/areqs', answer(200))).toBe(true);
    expect(await routeIsPresent('/api/v1/areqs', answer(500))).toBe(true);
    expect(await routeIsPresent('/api/v1/areqs', answer(401))).toBe(true);
    expect(
      await routeIsPresent('/api/v1/areqs', () => Promise.reject(new TypeError('offline'))),
    ).toBe(true);
  });
});
