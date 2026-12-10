/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PortalApiKeyManager (portal-and-admin.md PORT-11, PORT-14): an expired key
 * is dimmed like a revoked one and keeps no Revoke; a create whose answer
 * never arrives may still have made the key, so the modal closes, the list
 * reloads and the banner says so.
 *
 * Driven through a stand-in portal API that keeps its keys in memory, as the
 * server does: the create stores the key before its answer is lost.
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import { PortalApiKeyManager } from '../PortalApiKeyManager';
import { PortalApiProvider, type PortalApi } from '~/services/portal/context';
import { PortalApiError } from '~/services/portal/api';
import type { PortalApiKey, PortalCreateApiKeyResponse } from '~/services/portal/types';

/** The PORT-14 banner text for a create whose answer was lost. */
const MAY_HAVE_BEEN_CREATED =
  'The key may have been created. Check the list and revoke any key you did not get.';

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

const CREATED_AT = '2026-12-01T10:00:00Z';

/** A stand-in portal API over an in-memory key list. */
function standInApi(options: {
  keys?: PortalApiKey[];
  /** What the create does after storing the key: answer, or fail. */
  createAnswer: 'answer' | 'network-error' | 'refused';
}) {
  const keys = [...(options.keys ?? [])];
  const calls = { list: 0, create: 0 };
  const api = {
    listApiKeys: async () => {
      calls.list += 1;
      return { keys: [...keys], total: keys.length };
    },
    createApiKey: async (request: { description?: string }) => {
      calls.create += 1;
      if (options.createAnswer === 'refused') {
        throw new PortalApiError(422, { error: 'invalid', message: 'Description is too long' });
      }
      const id = `key-${calls.create}`;
      const created: PortalCreateApiKeyResponse = {
        id,
        key: `ahk_live_${id}_secret`,
        ...(request.description ? { description: request.description } : {}),
        created_at: CREATED_AT,
      };
      keys.push({
        id,
        key_prefix: `ahk_${id}`,
        is_active: true,
        ...(request.description ? { description: request.description } : {}),
        created_at: CREATED_AT,
      });
      // The server made the key; its answer never reaches the browser.
      if (options.createAnswer === 'network-error') throw new TypeError('Failed to fetch');
      return created;
    },
    revokeApiKey: async () => undefined,
  } as unknown as PortalApi;
  return { api, calls };
}

function renderManager(api: PortalApi) {
  render(() => (
    <PortalApiProvider api={api}>
      <PortalApiKeyManager />
    </PortalApiProvider>
  ));
}

async function createKey(description: string) {
  fireEvent.click(screen.getByRole('button', { name: /Create Key/ }));
  const form = await waitFor(() => {
    const found = document.getElementById('create-api-key-form');
    expect(found).not.toBeNull();
    return found as HTMLFormElement;
  });
  fireEvent.input(form.querySelector('input')!, { target: { value: description } });
  fireEvent.submit(form);
}

afterEach(cleanup);

describe('PortalApiKeyManager', () => {
  it('a_create_with_no_answer_reloads_the_list_and_warns', async () => {
    const logPath = writeTestLog(
      'portal-api-keys-create-no-answer',
      [
        'api=stand-in: the create stores the key, then the request fails with a network error',
        'expected=the modal closes, the list reloads with the new key, the banner warns (PORT-14)',
      ].join('\n'),
    );
    const { api, calls } = standInApi({ createAnswer: 'network-error' });
    renderManager(api);
    await waitFor(() => expect(calls.list, `log: ${logPath}`).toBe(1));

    await createKey('CI deploys');

    await waitFor(() => expect(calls.list, `log: ${logPath}`).toBe(2));
    await waitFor(() => expect(screen.getByText('ahk_key-1')).toBeTruthy());
    expect(screen.getByRole('alert').textContent, `log: ${logPath}`).toContain(
      MAY_HAVE_BEEN_CREATED,
    );
    expect(document.getElementById('create-api-key-form'), `log: ${logPath}`).toBeNull();
    // The key itself is lost with the answer: no key-created modal.
    expect(screen.queryByText('API Key Created'), `log: ${logPath}`).toBeNull();
  });

  it('a create that answers shows the key-created modal (control)', async () => {
    const { api, calls } = standInApi({ createAnswer: 'answer' });
    renderManager(api);
    await waitFor(() => expect(calls.list).toBe(1));

    await createKey('CI deploys');

    await waitFor(() => expect(screen.getByText('API Key Created')).toBeTruthy());
    expect(
      [...document.querySelectorAll('input')].some(
        input => (input as HTMLInputElement).value === 'ahk_live_key-1_secret',
      ),
    ).toBe(true);
    expect(screen.queryByText(MAY_HAVE_BEEN_CREATED)).toBeNull();
  });

  it("a create the server refuses keeps the modal open with the server's message", async () => {
    const { api, calls } = standInApi({ createAnswer: 'refused' });
    renderManager(api);
    await waitFor(() => expect(calls.list).toBe(1));

    await createKey('CI deploys');

    await waitFor(() =>
      expect(screen.getByRole('alert').textContent).toContain('Description is too long'),
    );
    expect(screen.getByRole('alert').textContent).not.toContain(MAY_HAVE_BEEN_CREATED);
    expect(document.getElementById('create-api-key-form')).not.toBeNull();
    expect(calls.list).toBe(1);
  });

  it('an expired key is dimmed like a revoked one and keeps no Revoke (PORT-11)', async () => {
    const { api } = standInApi({
      createAnswer: 'answer',
      keys: [
        { id: 'active', key_prefix: 'ahk_active', is_active: true, created_at: CREATED_AT },
        {
          id: 'expired',
          key_prefix: 'ahk_expired',
          is_active: true,
          expires_at: '2026-01-01T00:00:00Z',
          created_at: CREATED_AT,
        },
        { id: 'revoked', key_prefix: 'ahk_revoked', is_active: false, created_at: CREATED_AT },
      ],
    });
    renderManager(api);
    const row = (prefix: string) => screen.getByText(prefix).closest('tr')!;
    await waitFor(() => expect(screen.getByText('ahk_expired')).toBeTruthy());

    const revokeIn = (tr: HTMLElement) =>
      [...tr.querySelectorAll('button')].filter(button => button.textContent?.includes('Revoke'));
    expect(revokeIn(row('ahk_active'))).toHaveLength(1);
    expect(revokeIn(row('ahk_expired'))).toHaveLength(0);
    expect(revokeIn(row('ahk_revoked'))).toHaveLength(0);

    expect(row('ahk_expired').textContent).toContain('Expired');
    expect(row('ahk_expired').className).toBe(row('ahk_revoked').className);
    expect(row('ahk_expired').hasAttribute('data-dimmed')).toBe(true);
    expect(row('ahk_revoked').hasAttribute('data-dimmed')).toBe(true);
    expect(row('ahk_active').hasAttribute('data-dimmed')).toBe(false);
    expect(row('ahk_active').className).not.toBe(row('ahk_revoked').className);
  });
});
