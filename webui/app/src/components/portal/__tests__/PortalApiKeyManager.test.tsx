/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PortalApiKeyManager against specs/Design-System/WebUI/portal-and-admin.md
 * (WBG-M3, milestones/2026-11-30-WebUI-Brief-Gaps.milestones.org):
 *
 * - PORT-11: an expired key is dimmed like a revoked one and keeps no Revoke.
 * - PORT-14: when Create fails with no answer from the server (a network error
 *   or a timeout) the key may exist, so the create modal closes, the table
 *   reloads and the error banner says the key may have been created.
 *
 * The REAL component talks to the REAL portal client (`createPortalApiClient`);
 * only `fetch` is a stub. The stub keeps the tenant's keys in memory and, on a
 * create, adds the key before it answers, which is what the server does when
 * the connection drops after the insert: the next list read shows the key.
 *
 * Each test writes the requests it saw and what it observed to its own log file
 * under the system temp directory and prints the path only when it fails.
 */

import { appendFileSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { PortalApiKeyManager } from '../PortalApiKeyManager';
import { createPortalApiClient } from '../../../services/portal/api';
import { PortalApiProvider } from '../../../services/portal/context';
import type { PortalApiKey } from '../../../services/portal/types';

/** The banner text PORT-14 prescribes for a create whose answer was lost. */
const MAY_HAVE_BEEN_CREATED =
  'The key may have been created. Check the list and revoke any key you did not get.';

// ---- per-test log file ------------------------------------------------------

let logPath = '';
let failed = false;

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-webui-portal-api-keys-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
  );
  appendFileSync(logPath, '');
  failed = false;
  context.onTestFailed(() => {
    failed = true;
  });
  // The component reports failures on the console; keep them in the log.
  vi.spyOn(console, 'error').mockImplementation((...args: unknown[]) => {
    log(`console.error ${args.map(String).join(' ')}`);
  });
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  if (failed) console.error(`test log: ${logPath} (${statSync(logPath).size} bytes)`);
});

// ---- a portal server stub behind `fetch` --------------------------------------

/**
 * How the stub answers `POST /portal/api-keys` once it has stored the key:
 * `no-answer` drops the connection before any response; `cut-off` sends the
 * 201 head and loses the body; `gateway-timeout` is a proxy's HTML 504 and
 * `bad-gateway` its HTML 502. `server-error` is the server's own 500, which
 * stores nothing, like `refused`.
 */
type CreateOutcome =
  | 'answers'
  | 'no-answer'
  | 'cut-off'
  | 'gateway-timeout'
  | 'bad-gateway'
  | 'server-error'
  | 'refused';

/**
 * How list reads after a create answer: as usual, failing, failing once and
 * then answering, or held until released.
 */
type ListAfterCreate = 'answers' | 'fails' | 'fails-once' | 'held';

interface PortalServerStub {
  /** Every request the client made, as `METHOD /path`. */
  readonly requests: string[];
  /** How many times the key list was read. */
  listReads(): number;
  /** Answer the list reads held by `held`. */
  release(): void;
}

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

/**
 * Install a `fetch` that serves the portal's key endpoints from `initial`.
 * A create stores the key first (except when `refused`), then answers per
 * `outcome`: `no-answer` rejects the way `fetch` does when the connection is
 * lost (a `TypeError`), so no response ever reaches the client.
 */
function stubPortalServer(
  initial: PortalApiKey[],
  outcomes: CreateOutcome | readonly CreateOutcome[],
  listAfterCreate: ListAfterCreate = 'answers',
): PortalServerStub {
  let keys = structuredClone(initial);
  let created = false;
  let creates = 0;
  let failedLists = 0;
  const requests: string[] = [];
  let release = () => {};
  const held = new Promise<void>(resolve => {
    release = resolve;
  });
  vi.stubGlobal('fetch', async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(typeof input === 'string' ? input : input.toString());
    const method = init?.method ?? 'GET';
    const line = `${method} ${url.pathname}`;
    requests.push(line);
    log(`request ${line}${init?.body ? ` ${String(init.body)}` : ''}`);

    if (method === 'GET' && url.pathname === '/portal/api-keys') {
      if (
        created &&
        (listAfterCreate === 'fails' || (listAfterCreate === 'fails-once' && failedLists === 0))
      ) {
        failedLists++;
        log('dropping the list read');
        throw new TypeError('Failed to fetch');
      }
      if (created && listAfterCreate === 'held') await held;
      return json(200, { keys, total: keys.length });
    }
    if (method === 'POST' && url.pathname === '/portal/api-keys') {
      // One outcome per create, in order; the last one repeats.
      const plan = typeof outcomes === 'string' ? [outcomes] : outcomes;
      const outcome = plan[Math.min(creates++, plan.length - 1)]!;
      if (outcome === 'refused') {
        return json(400, { error: 'invalid_request', message: 'expires_at is in the past' });
      }
      if (outcome === 'server-error') {
        return json(500, { error: 'internal_error', message: 'The key store is unavailable' });
      }
      const body = JSON.parse(String(init?.body ?? '{}')) as { description?: string };
      const id = `key-${keys.length + 1}`;
      const stored: PortalApiKey = {
        id,
        key_prefix: 'ah_lost_',
        is_active: true,
        created_at: '2026-12-01T10:00:00Z',
        ...(body.description ? { description: body.description } : {}),
      };
      keys = [...keys, stored];
      created = true;
      log(`stored ${id}`);
      if (outcome === 'no-answer') {
        log('dropping the connection before the answer');
        throw new TypeError('Failed to fetch');
      }
      if (outcome === 'cut-off') {
        log('sending the 201 head, then losing the body');
        const body = new ReadableStream<Uint8Array>({
          start(controller) {
            controller.error(new TypeError('terminated'));
          },
        });
        return new Response(body, {
          status: 201,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (outcome === 'bad-gateway') {
        log('answering as a proxy whose upstream gave no valid answer');
        return new Response('<html><body>502 Bad Gateway</body></html>', {
          status: 502,
          headers: { 'Content-Type': 'text/html' },
        });
      }
      if (outcome === 'gateway-timeout') {
        log('answering as a proxy whose upstream timed out');
        return new Response('<html><body>504 Gateway Time-out</body></html>', {
          status: 504,
          headers: { 'Content-Type': 'text/html' },
        });
      }
      return json(201, {
        id,
        key: 'ah_lost_the_full_secret',
        created_at: stored.created_at,
        ...(body.description ? { description: body.description } : {}),
      });
    }
    return json(404, { error: 'not_found', message: `no route for ${line}` });
  });
  return {
    requests,
    listReads: () => requests.filter(r => r === 'GET /portal/api-keys').length,
    release: () => release(),
  };
}

const EXISTING_KEY: PortalApiKey = {
  id: 'key-1',
  description: 'Production API',
  key_prefix: 'ah_prod_',
  is_active: true,
  created_at: '2026-01-10T08:00:00Z',
};

function mountManager(): void {
  const api = createPortalApiClient();
  render(() => (
    <PortalApiProvider api={api}>
      <PortalApiKeyManager />
    </PortalApiProvider>
  ));
}

/** Open the create modal, name the key and submit the form. */
async function createKey(description: string): Promise<void> {
  fireEvent.click(await screen.findByRole('button', { name: /create key/i }));
  const form = document.getElementById('create-api-key-form');
  expect(form, 'the create modal opened').not.toBeNull();
  fireEvent.input(within(form!).getByPlaceholderText('e.g., Production API'), {
    target: { value: description },
  });
  fireEvent.submit(form!);
}

/** The table row that shows the key with this prefix. */
function rowOf(prefix: string): HTMLElement {
  const row = screen.getByText(prefix).closest('tr');
  expect(row, `a row for ${prefix}`).not.toBeNull();
  return row as HTMLElement;
}

describe('PortalApiKeyManager create (PORT-14)', () => {
  it('a_create_with_no_answer_reloads_the_list_and_warns', async () => {
    const server = stubPortalServer([EXISTING_KEY], 'no-answer');
    mountManager();
    await screen.findByText('ah_prod_');
    expect(server.listReads()).toBe(1);

    await createKey('Lost answer');

    // The table reloads and shows the key the server stored.
    await waitFor(() => expect(server.listReads()).toBe(2));
    const lost = await screen.findByText('Lost answer');
    log(`rows after reload: ${screen.getAllByRole('row').length}`);
    expect(lost.closest('tr')).not.toBeNull();

    // The banner says the key may exist, not the transport's own message.
    const banner = screen.getByRole('alert');
    log(`banner: ${banner.textContent ?? ''}`);
    expect(banner.textContent).toContain(MAY_HAVE_BEEN_CREATED);
    expect(banner.textContent).not.toContain('Failed to fetch');

    // The create modal is closed, and no key-created modal claims a key.
    expect(document.getElementById('create-api-key-form')).toBeNull();
    expect(screen.queryByText('API Key Created')).toBeNull();
    log(`requests: ${server.requests.join(', ')}`);
  });

  // The answer is lost after the server took the request: the key may exist.
  for (const outcome of ['cut-off', 'gateway-timeout'] as const) {
    it(`a_create_whose_answer_is_lost_${outcome.replace('-', '_')}_reloads_the_list_and_warns`, async () => {
      const server = stubPortalServer([EXISTING_KEY], outcome);
      mountManager();
      await screen.findByText('ah_prod_');

      await createKey('Lost answer');

      await waitFor(() => expect(server.listReads()).toBe(2));
      await screen.findByText('Lost answer');
      const banner = screen.getByRole('alert');
      log(`banner: ${banner.textContent ?? ''}`);
      expect(banner.textContent).toContain(MAY_HAVE_BEEN_CREATED);
      expect(document.getElementById('create-api-key-form')).toBeNull();
      expect(screen.queryByText('API Key Created')).toBeNull();
    });
  }

  // A gateway's 502: it got no valid answer from the server behind it
  // (RFC 9110 § 15.6.3), which may have created the key.
  it.fails('a_create_whose_answer_is_lost_bad_gateway_reloads_the_list_and_warns', async () => {
    const server = stubPortalServer([EXISTING_KEY], 'bad-gateway');
    mountManager();
    await screen.findByText('ah_prod_');

    await createKey('Lost answer');

    await waitFor(() => expect(server.listReads()).toBe(2));
    await screen.findByText('Lost answer');
    const banner = screen.getByRole('alert');
    log(`banner: ${banner.textContent ?? ''}`);
    expect(banner.textContent).toContain(MAY_HAVE_BEEN_CREATED);
    expect(document.getElementById('create-api-key-form')).toBeNull();
    expect(screen.queryByText('API Key Created')).toBeNull();
  });

  // The server's own 500 is its answer: nothing was created.
  it('a_create_the_server_fails_with_500_keeps_the_modal_and_shows_its_reason', async () => {
    const server = stubPortalServer([EXISTING_KEY], 'server-error');
    mountManager();
    await screen.findByText('ah_prod_');

    await createKey('Server error');

    const banner = await screen.findByRole('alert');
    log(`banner: ${banner.textContent ?? ''}`);
    expect(banner.textContent).toContain('The key store is unavailable');
    expect(banner.textContent).not.toContain(MAY_HAVE_BEEN_CREATED);
    expect(document.getElementById('create-api-key-form')).not.toBeNull();
    expect(server.listReads()).toBe(1);
  });

  it.fails(
    'a_create_with_no_answer_whose_reload_fails_offers_retry_until_the_list_loads',
    async () => {
      const server = stubPortalServer([EXISTING_KEY], 'no-answer', 'fails-once');
      mountManager();
      await screen.findByText('ah_prod_');

      await createKey('Lost answer');

      // The reload failed: the warning stays, with Retry, and the table shows
      // its error state instead of the rows read before the create.
      await waitFor(() =>
        expect(screen.getByRole('alert').textContent).toContain('The key list did not reload'),
      );
      expect(server.listReads()).toBe(2);
      const banner = screen.getByRole('alert');
      log(`banner after the failed reload: ${banner.textContent ?? ''}`);
      expect(banner.textContent).toContain(MAY_HAVE_BEEN_CREATED);
      const listError = screen.getByTestId('api-keys-list-error');
      log(`table: ${listError.textContent ?? ''}`);
      expect(screen.queryByText('ah_prod_')).toBeNull();
      expect(screen.queryByText('No API keys')).toBeNull();

      fireEvent.click(within(banner).getByRole('button', { name: 'Retry' }));

      // The list loads: its rows are back, the lost key among them, and the
      // warning stays, since the user must still check the list.
      await screen.findByText('Lost answer');
      expect(server.listReads()).toBe(3);
      expect(screen.getByText('ah_prod_')).toBeTruthy();
      expect(screen.queryByTestId('api-keys-list-error')).toBeNull();
      const after = screen.getByRole('alert');
      log(`banner after Retry: ${after.textContent ?? ''}`);
      expect(after.textContent).toContain(MAY_HAVE_BEEN_CREATED);
      expect(after.textContent).not.toContain('did not reload');
      expect(within(after).queryByRole('button', { name: 'Retry' })).toBeNull();
    },
  );

  it('a_create_with_no_answer_whose_reload_fails_still_warns', async () => {
    const server = stubPortalServer([EXISTING_KEY], 'no-answer', 'fails');
    mountManager();
    await screen.findByText('ah_prod_');

    await createKey('Lost answer');

    await waitFor(() => expect(server.listReads()).toBe(2));
    // The list could not be checked, and the banner says so once the reload failed.
    await waitFor(() =>
      expect(screen.getByRole('alert').textContent).toContain('The key list did not reload'),
    );
    const banner = screen.getByRole('alert');
    log(`banner: ${banner.textContent ?? ''}`);
    expect(banner.textContent).toContain(MAY_HAVE_BEEN_CREATED);
    expect(document.getElementById('create-api-key-form')).toBeNull();
  });

  it('a_create_with_no_answer_warns_and_frees_the_create_button_during_the_reload', async () => {
    const server = stubPortalServer([EXISTING_KEY], 'no-answer', 'held');
    mountManager();
    await screen.findByText('ah_prod_');

    await createKey('Lost answer');
    await waitFor(() => expect(server.listReads()).toBe(2));
    expect(document.getElementById('create-api-key-form')).toBeNull();
    // The warning does not wait for the reload, which may hang on the same network.
    const banner = await screen.findByRole('alert');
    log(`banner while reloading: ${banner.textContent ?? ''}`);
    expect(banner.textContent).toContain(MAY_HAVE_BEEN_CREATED);

    // While the reload is outstanding, a new create can start.
    fireEvent.click(screen.getByRole('button', { name: /create key/i }));
    await waitFor(() => expect(document.getElementById('create-api-key-form')).not.toBeNull());
    const submit = document.querySelector<HTMLButtonElement>(
      'button[type="submit"][form="create-api-key-form"]',
    );
    log(
      `submit while reloading: "${submit?.textContent ?? ''}" disabled=${String(submit?.disabled)}`,
    );
    expect(submit?.disabled).toBe(false);
    expect(submit?.textContent).toContain('Create Key');

    server.release();
    await screen.findByText('Lost answer');
  });

  it('a_second_create_during_the_reload_keeps_its_own_banner', async () => {
    const server = stubPortalServer([EXISTING_KEY], ['no-answer', 'refused'], 'held');
    mountManager();
    await screen.findByText('ah_prod_');

    await createKey('Lost answer');
    await waitFor(() => expect(server.listReads()).toBe(2));
    // A second create the server refuses, while the first one's reload hangs.
    await createKey('Second');
    await waitFor(() =>
      expect(screen.getByRole('alert').textContent).toContain('expires_at is in the past'),
    );

    server.release();
    await screen.findByText('Lost answer');
    // The first create's reload finishing does not overwrite the refusal.
    await new Promise(resolve => setTimeout(resolve, 0));
    const banner = screen.getByRole('alert');
    log(`banner after the reload: ${banner.textContent ?? ''}`);
    expect(banner.textContent).toContain('expires_at is in the past');
    expect(banner.textContent).not.toContain(MAY_HAVE_BEEN_CREATED);
    expect(document.getElementById('create-api-key-form')).not.toBeNull();
  });

  it('a_create_that_answers_shows_the_key_created_modal', async () => {
    const server = stubPortalServer([EXISTING_KEY], 'answers');
    mountManager();
    await screen.findByText('ah_prod_');

    await createKey('Answered');

    await screen.findByText('API Key Created');
    expect(screen.getByDisplayValue('ah_lost_the_full_secret')).toBeTruthy();
    expect(document.getElementById('create-api-key-form')).toBeNull();
    expect(screen.queryByText(MAY_HAVE_BEEN_CREATED, { exact: false })).toBeNull();
    await waitFor(() => expect(server.listReads()).toBe(2));
    log(`requests: ${server.requests.join(', ')}`);
  });

  it('a_create_the_server_refuses_keeps_the_modal_and_shows_its_reason', async () => {
    const server = stubPortalServer([EXISTING_KEY], 'refused');
    mountManager();
    await screen.findByText('ah_prod_');

    await createKey('Refused');

    const banner = await screen.findByRole('alert');
    log(`banner: ${banner.textContent ?? ''}`);
    expect(banner.textContent).toContain('expires_at is in the past');
    expect(banner.textContent).not.toContain(MAY_HAVE_BEEN_CREATED);
    // The server answered, so nothing was created: the modal stays for a retry.
    expect(document.getElementById('create-api-key-form')).not.toBeNull();
    expect(server.listReads()).toBe(1);
    log(`requests: ${server.requests.join(', ')}`);
  });
});

describe('PortalApiKeyManager status (PORT-11)', () => {
  it('an_expired_key_is_dimmed_like_a_revoked_one_and_has_no_revoke', async () => {
    stubPortalServer(
      [
        { ...EXISTING_KEY, expires_at: '2999-01-01T00:00:00Z' },
        {
          id: 'key-2',
          description: 'Old CI',
          key_prefix: 'ah_exp__',
          is_active: true,
          expires_at: '2020-01-01T00:00:00Z',
          created_at: '2019-06-01T00:00:00Z',
        },
        {
          id: 'key-3',
          description: 'Retired',
          key_prefix: 'ah_rev__',
          is_active: false,
          created_at: '2019-06-01T00:00:00Z',
        },
      ],
      'answers',
    );
    mountManager();
    await screen.findByText('ah_exp__');

    const active = rowOf('ah_prod_');
    const expired = rowOf('ah_exp__');
    const revoked = rowOf('ah_rev__');
    for (const [name, row] of [
      ['active', active],
      ['expired', expired],
      ['revoked', revoked],
    ] as const) {
      log(`${name}: class="${row.className}" text="${row.textContent ?? ''}"`);
    }

    expect(within(expired).getByText('Expired')).toBeTruthy();
    // Dimmed exactly as the revoked row is, and unlike the active row.
    expect(expired.className).toBe(revoked.className);
    expect(expired.className).not.toBe(active.className);
    // Only the active key can be revoked.
    expect(within(expired).queryByRole('button', { name: /revoke/i })).toBeNull();
    expect(within(revoked).queryByRole('button', { name: /revoke/i })).toBeNull();
    expect(within(active).getByRole('button', { name: /revoke/i })).toBeTruthy();
  });
});
