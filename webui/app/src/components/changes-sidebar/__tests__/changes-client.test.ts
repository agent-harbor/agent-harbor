/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task page's branch changes: `GET /api/v1/sessions/{id}/changes`, the
 * review record where that answers 404, and an empty record where the review
 * record's route is missing too (the server does not have it yet).
 */

import { describe, expect, it } from 'vitest';

import { createHttpChangesApi, emptyReviewRecord } from '../changes-api';
import { withReviewRecordFallback } from '../changes-client';

function server(answers: Record<string, { status: number; body?: unknown }>) {
  const calls: string[] = [];
  const fetchImpl = async (url: string) => {
    calls.push(url);
    const answer = answers[url] ?? { status: 404, body: { error: 'not found' } };
    return new Response(JSON.stringify(answer.body ?? {}), { status: answer.status });
  };
  return { calls, api: withReviewRecordFallback(createHttpChangesApi({ fetchImpl })) };
}

const CHANGES = '/api/v1/sessions/s1/changes';
const RECORD = '/api/v1/tasks/s1/review-record';

describe('withReviewRecordFallback', () => {
  it("reads the session's changes when the route answers", async () => {
    const branch = {
      repo: 'r',
      branch: 'b',
      sessionId: 's1',
      stage: 'working',
      record: emptyReviewRecord(),
      byMilestone: [],
      byCommit: [],
    };
    const { api, calls } = server({ [CHANGES]: { status: 200, body: branch } });
    expect(await api.sessionChanges('s1')).toEqual(branch);
    expect(calls).toEqual([CHANGES]);
  });

  it('reads the review record where the session route answers 404', async () => {
    const record = { ...emptyReviewRecord(), spec_files: [] };
    const { api, calls } = server({ [RECORD]: { status: 200, body: record } });
    const branch = await api.sessionChanges('s1');
    expect(branch.record).toEqual(record);
    expect(calls).toEqual([CHANGES, RECORD]);
  });

  it('degrades to an empty record where the review record route is missing too', async () => {
    const { api } = server({});
    const branch = await api.sessionChanges('s1');
    expect(branch).toMatchObject({ sessionId: 's1', record: emptyReviewRecord(), byMilestone: [] });
  });

  it('degrades to an empty record where the review record read fails', async () => {
    const { api } = server({ [RECORD]: { status: 500 } });
    expect((await api.sessionChanges('s1')).record).toEqual(emptyReviewRecord());
  });

  it('reports any other failure of the session route', async () => {
    const { api, calls } = server({ [CHANGES]: { status: 500, body: { error: 'git failed' } } });
    await expect(api.sessionChanges('s1')).rejects.toMatchObject({ status: 500 });
    expect(calls).toEqual([CHANGES]);
  });
});
