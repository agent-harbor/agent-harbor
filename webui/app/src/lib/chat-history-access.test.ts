/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests of the history sidebar's sign-in detection (SDS5). The responses are
 * real `Response` objects built the way the daemon's data-endpoint middleware
 * answers (`crates/ah-rest-server/src/data_auth.rs`); no fetch is mocked.
 */

import { describe, expect, it } from 'vitest';

import { ApiClientError } from '@agent-harbor/rest-client';

import {
  DATA_AUTH_REQUIRED_PROBLEM,
  isSignInRequired,
  isSignInRequiredError,
} from './chat-history-access';

function problem(status: number, type: string, headers: Record<string, string> = {}): Response {
  return new Response(JSON.stringify({ type, title: 'invented', status }), {
    status,
    headers: { 'content-type': 'application/problem+json', ...headers },
  });
}

describe('isSignInRequired', () => {
  it('recognises the daemon refusing a WebUI that has not signed in', async () => {
    // The daemon's refusal carries both the challenge and the problem type.
    expect(
      await isSignInRequired(
        problem(401, DATA_AUTH_REQUIRED_PROBLEM, {
          'www-authenticate': 'AhSessionToken, AhUiToken',
        }),
      ),
    ).toBe(true);
    // Either one is enough.
    expect(await isSignInRequired(problem(401, DATA_AUTH_REQUIRED_PROBLEM))).toBe(true);
    expect(
      await isSignInRequired(
        new Response('', { status: 401, headers: { 'www-authenticate': 'AhUiToken' } }),
      ),
    ).toBe(true);
  });

  it('leaves the body readable', async () => {
    const response = problem(401, DATA_AUTH_REQUIRED_PROBLEM);
    expect(await isSignInRequired(response)).toBe(true);
    expect(((await response.json()) as { type: string }).type).toBe(DATA_AUTH_REQUIRED_PROBLEM);
  });

  it('does not treat other failures as a sign-in problem', async () => {
    for (const response of [
      new Response('{"items":[]}', { status: 200 }),
      problem(503, 'https://docs.example.com/errors/history-unavailable'),
      problem(403, 'https://docs.example.com/errors/data-source-not-granted'),
      problem(401, 'https://docs.example.com/errors/unauthorized'),
      new Response('not json', { status: 401 }),
      new Response('', { status: 401, headers: { 'www-authenticate': 'Bearer' } }),
    ]) {
      expect(await isSignInRequired(response), String(response.status)).toBe(false);
    }
  });
});

describe('isSignInRequiredError', () => {
  // The errors are the REST client's own, built from the same responses, so
  // the test covers the shape the account limits page actually catches.
  it('recognises the client error of a data endpoint refusing an unsigned WebUI', async () => {
    const error = await ApiClientError.fromResponse(problem(401, DATA_AUTH_REQUIRED_PROBLEM));
    expect(isSignInRequiredError(error)).toBe(true);
  });

  it('does not treat other errors as a sign-in problem', async () => {
    for (const response of [
      problem(401, 'https://docs.example.com/errors/unauthorized'),
      problem(403, DATA_AUTH_REQUIRED_PROBLEM),
      problem(503, 'https://docs.example.com/errors/service-unavailable'),
      new Response('not json', { status: 401 }),
    ]) {
      const error = await ApiClientError.fromResponse(response);
      expect(isSignInRequiredError(error), String(response.status)).toBe(false);
    }
    for (const value of [null, undefined, 'error', new Error('network down'), { status: 401 }]) {
      expect(isSignInRequiredError(value)).toBe(false);
    }
  });
});
