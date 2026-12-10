/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The invitation page's live reads against the platform's answers:
 * `GET /api/v1/auth/invite/:token` (`InvitationDetailsResponse`, camelCase)
 * and `GET /api/v1/user/me` (auth.md AUTH-40, AUTH-43, AUTH-46). `fetch` is a
 * stand-in that answers as the server does.
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { afterEach, describe, expect, it, vi } from 'vitest';

import { createLiveAuthPageServices } from '../live-services';

afterEach(() => {
  vi.restoreAllMocks();
});

/** A unique log file for one test; its path goes in the assertion messages. */
function writeTestLog(name: string, lines: string[]): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `invite-live-${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, `${lines.join('\n')}\n`);
  return `log: ${path}`;
}

/** `fetch` answering `status` with `body` as JSON, recording the URLs and the abort signals. */
function answer(status: number, body: unknown) {
  const urls: string[] = [];
  const signals: unknown[] = [];
  vi.restoreAllMocks();
  vi.spyOn(globalThis, 'fetch').mockImplementation(async (input: RequestInfo | URL, init) => {
    urls.push(String(input));
    signals.push(init?.signal);
    return new Response(JSON.stringify(body), {
      status,
      headers: { 'Content-Type': 'application/json' },
    });
  });
  return { urls, signals };
}

const DETAILS = {
  orgName: 'Acme Corp',
  orgSlug: 'acme',
  email: 'alice@example.com',
  role: 'member',
  expiresAt: '2026-12-24T12:00:00.000Z',
  status: 'pending',
};

describe('the invitation page reads the platform', () => {
  it('maps the invitation details, with the inviter when sent', async () => {
    const { urls } = answer(200, { ...DETAILS, inviterName: 'Jane Smith' });
    const details = await createLiveAuthPageServices().readInvitation('tok/1');
    const log = writeTestLog('details', [JSON.stringify(urls), JSON.stringify(details)]);
    expect(urls, log).toEqual(['/api/v1/auth/invite/tok%2F1']);
    expect(details, log).toEqual({
      organization: 'Acme Corp',
      email: 'alice@example.com',
      role: 'member',
      status: 'pending',
      expiresAt: '2026-12-24T12:00:00.000Z',
      inviter: 'Jane Smith',
    });
  });

  it('reads an accepted invitation without an inviter (control)', async () => {
    answer(200, { ...DETAILS, status: 'accepted' });
    const details = await createLiveAuthPageServices().readInvitation('tok-1');
    const log = writeTestLog('accepted', [JSON.stringify(details)]);
    expect(details, log).toMatchObject({ status: 'accepted' });
    expect(details !== 'not-found' && 'inviter' in details, log).toBe(false);
  });

  it('a 404 is a token the server does not know', async () => {
    answer(404, { error: 'not found' });
    const details = await createLiveAuthPageServices().readInvitation('tok-1');
    const log = writeTestLog('not-found', [JSON.stringify(details)]);
    expect(details, log).toBe('not-found');
  });

  it('another failure, or details without their fields, rejects', async () => {
    const lines: string[] = [];
    answer(500, { error: 'boom' });
    const failed = await createLiveAuthPageServices()
      .readInvitation('tok-1')
      .then(
        () => 'resolved',
        (error: Error) => error.message,
      );
    lines.push(`500: ${failed}`);
    answer(200, { ...DETAILS, status: 'revoked' });
    const unknownStatus = await createLiveAuthPageServices()
      .readInvitation('tok-1')
      .then(
        () => 'resolved',
        (error: Error) => error.message,
      );
    lines.push(`unknown status: ${unknownStatus}`);
    const log = writeTestLog('rejects', lines);
    expect(failed, log).toContain('(500)');
    expect(unknownStatus, log).toBe('The invitation details are incomplete.');
  });

  it('both reads give up after 15 s', async () => {
    const asked = answer(200, { ...DETAILS, email: 'bob@example.com' });
    const timeout = vi.spyOn(AbortSignal, 'timeout');
    await createLiveAuthPageServices().readInvitation('tok-1');
    await createLiveAuthPageServices().signedInEmail();
    const log = writeTestLog('timeout', [
      `timeouts=${JSON.stringify(timeout.mock.calls)}`,
      `signals=${asked.signals.length}`,
    ]);
    expect(timeout.mock.calls, log).toEqual([[15_000], [15_000]]);
    // Each read carries the signal its time-out made.
    const made = timeout.mock.results.map(result => result.value as AbortSignal);
    expect(asked.signals.length, log).toBe(made.length);
    asked.signals.forEach((signal, index) => expect(signal, log).toBe(made[index]));
  });

  it("the signed-in email is /user/me's, and null when signed out", async () => {
    const { urls } = answer(200, { id: 'u-1', email: 'bob@example.com' });
    const signedIn = await createLiveAuthPageServices().signedInEmail();
    answer(401, { error: 'unauthorized' });
    const signedOut = await createLiveAuthPageServices().signedInEmail();
    const log = writeTestLog('me', [JSON.stringify(urls), `${signedIn} / ${signedOut}`]);
    expect(urls, log).toEqual(['/api/v1/user/me']);
    expect(signedIn, log).toBe('bob@example.com');
    expect(signedOut, log).toBeNull();
  });
});
