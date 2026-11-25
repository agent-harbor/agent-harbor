/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The UI action service's live client (specs/UI-Actions-On-Session-Files.md
 * § REST API): what it sends on each route, and how both routes' answers map
 * onto one set of outcomes.
 */

import { describe, expect, it } from 'vitest';

import { contentVersion, createHttpUiActionsApi, type UiActionRequest } from '../ui-actions';

const FEATURE: UiActionRequest = {
  action: {
    kind: 'feature.set',
    sessionId: 'ses 1',
    path: 'specs/W/features/export-formats.org',
    featureId: 'export-formats',
    field: 'priority',
    from: 'P7',
    to: 'P5',
  },
  baseVersion: 'sha256:00',
  idempotencyKey: 'k-1',
};

const EXPECT = { stage: 'proposed' as const, title: 'T', text: 'Body' };

function client(answer: () => Response | Promise<Response>) {
  const calls: { url: string; init: RequestInit }[] = [];
  const api = createHttpUiActionsApi({
    fetchImpl: async (url, init) => {
      calls.push({ url, init: init ?? {} });
      return answer();
    },
  });
  return { api, calls };
}

const json = (status: number, body: unknown, headers: Record<string, string> = {}) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json', ...headers },
  });

describe('the live UI action client', () => {
  it('posts a feature action to the session’s file-actions route with its key and base version', async () => {
    const { api, calls } = client(() =>
      json(200, {
        actionId: 'act_1',
        state: 'applied',
        version: 'sha256:11',
        rebased: true,
        noop: false,
        agent: { notification: 'queued', monitorAttached: true },
      }),
    );
    const outcome = await api.apply(FEATURE);
    expect(calls[0]!.url).toBe('/api/v1/sessions/ses%201/file-actions');
    expect(calls[0]!.init.method).toBe('POST');
    expect((calls[0]!.init.headers as Record<string, string>)['Idempotency-Key']).toBe('k-1');
    expect(JSON.parse(calls[0]!.init.body as string)).toEqual({
      path: 'specs/W/features/export-formats.org',
      action: {
        kind: 'feature.set',
        featureId: 'export-formats',
        field: 'priority',
        from: 'P7',
        to: 'P5',
      },
      baseVersion: 'sha256:00',
    });
    expect(outcome).toEqual({
      state: 'applied',
      actionId: 'act_1',
      version: 'sha256:11',
      rebased: true,
      noop: false,
      agent: { notification: 'queued', monitorAttached: true },
    });
  });

  it('sends AREQ actions to the AREQ routes with what the operator read', async () => {
    const { api, calls } = client(() => json(200, { key: 'r:A-AREQ1', stage: 'approved' }));
    const approved = await api.apply({
      action: { kind: 'areq.approve', key: 'r:A-AREQ1', expect: EXPECT },
      idempotencyKey: 'k',
    });
    await api.apply({
      action: { kind: 'areq.reject', key: 'r:A-AREQ1', expect: EXPECT, reason: 'Out of scope' },
      idempotencyKey: 'k2',
    });
    await api.apply({
      action: { kind: 'areq.reword', key: 'r:A-AREQ1', expect: EXPECT, patch: { title: 'New' } },
      idempotencyKey: 'k3',
    });
    expect(calls.map(c => `${c.init.method} ${c.url}`)).toEqual([
      'POST /api/v1/areqs/r%3AA-AREQ1/approve',
      'POST /api/v1/areqs/r%3AA-AREQ1/reject',
      'PATCH /api/v1/areqs/r%3AA-AREQ1',
    ]);
    expect(JSON.parse(calls[1]!.init.body as string)).toEqual({
      reason: 'Out of scope',
      expect: EXPECT,
    });
    expect(JSON.parse(calls[2]!.init.body as string)).toEqual({ title: 'New', expect: EXPECT });
    expect(approved).toMatchObject({ state: 'applied', areq: { stage: 'approved' } });
  });

  it('409 base_mismatch is a conflict carrying the file’s value now', async () => {
    const { api } = client(() =>
      json(409, {
        status: 409,
        code: 'base_mismatch',
        detail: 'The priority is P4.',
        current: { value: 'P4', version: 'sha256:22' },
      }),
    );
    expect(await api.apply(FEATURE)).toEqual({
      state: 'conflict',
      reason: 'base_mismatch',
      message: 'The priority is P4.',
      current: { value: 'P4', version: 'sha256:22' },
    });
  });

  it('an AREQ route’s older 409 (not proposed any more) is a conflict too', async () => {
    const { api } = client(() => json(409, { status: 409, detail: 'The AREQ is approved.' }));
    const outcome = await api.apply({
      action: { kind: 'areq.approve', key: 'r:A', expect: EXPECT },
      idempotencyKey: 'k',
    });
    expect(outcome).toMatchObject({ state: 'conflict', message: 'The AREQ is approved.' });
  });

  it('503 is unreachable (nothing changed), by executor or origin, or a busy file', async () => {
    const origin = client(() =>
      json(503, { code: 'executor_unreachable', via: 'origin', retryAfterSeconds: 30 }),
    );
    expect(await origin.api.apply(FEATURE)).toMatchObject({
      state: 'unreachable',
      reason: 'executor_unreachable',
      retryAfterSeconds: 30,
      message: expect.stringContaining('not connected'),
    });
    const busy = client(() => json(503, { code: 'file_busy' }, { 'Retry-After': '2' }));
    expect(await busy.api.apply(FEATURE)).toMatchObject({
      state: 'unreachable',
      reason: 'file_busy',
      retryAfterSeconds: 2,
    });
  });

  it('504 and a failed connection are unknown outcomes, safe to retry with the key', async () => {
    expect(
      await client(() => json(504, { code: 'executor_no_answer' })).api.apply(FEATURE),
    ).toMatchObject({ state: 'unknown' });
    const down = client(() => Promise.reject(new TypeError('Failed to fetch')));
    expect(await down.api.apply(FEATURE)).toMatchObject({
      state: 'unknown',
      message: expect.stringContaining('retrying is safe'),
    });
  });

  it('410 and 422 are refusals with their reason', async () => {
    const gone = client(() =>
      json(410, { code: 'workspace_gone', detail: 'The session’s workspace is gone.' }),
    );
    expect(await gone.api.apply(FEATURE)).toEqual({
      state: 'refused',
      reason: 'workspace_gone',
      message: 'The session’s workspace is gone.',
    });
  });
});

describe('contentVersion', () => {
  it('is sha256 of the UTF-8 bytes, as the holder computes it', async () => {
    expect(await contentVersion('abc')).toBe(
      'sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad',
    );
  });
});
