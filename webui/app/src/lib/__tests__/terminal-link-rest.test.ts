/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The terminal links' REST lookups (specs/WebUI-Terminal-Links.md TLINK-AREQ2):
 * a 404 is an answer ("no"), any other error is a failure.
 *
 * Mocks, and why: the REST client is a stub returning chosen responses and
 * errors, because the rule under test is the translation of each outcome;
 * the client's own requests are covered by the rest-client tests.
 */

import { describe, expect, it } from 'vitest';

import { ApiClientError, type Session } from '@agent-harbor/rest-client';

import { terminalLinkLookups, type TerminalLinkApi } from '../terminal-link-rest';

function api(overrides: Partial<TerminalLinkApi>): TerminalLinkApi {
  const unexpected = async () => {
    throw new Error('unexpected call');
  };
  return {
    getSession: unexpected,
    resolveSessionPath: unexpected,
    getSessionFileMetadata: unexpected,
    ...overrides,
  };
}

describe('terminal link REST lookups', () => {
  it('tlink_areq2_a_404_is_no_and_other_errors_are_failures', async () => {
    const notFound = new ApiClientError('not found', 404);
    const unavailable = new ApiClientError('executor unavailable', 503);

    const missing = terminalLinkLookups(
      api({
        getSession: async () => {
          throw notFound;
        },
        getSessionFileMetadata: async () => {
          throw notFound;
        },
      }),
    );
    expect(await missing.lookupSession('x')).toBeNull();
    expect(await missing.fileExists('s', 'src/lib.rs', undefined)).toBe(false);

    const down = terminalLinkLookups(
      api({
        getSession: async () => {
          throw unavailable;
        },
        getSessionFileMetadata: async () => {
          throw unavailable;
        },
      }),
    );
    await expect(down.lookupSession('x')).rejects.toBe(unavailable);
    await expect(down.fileExists('s', 'src/lib.rs', undefined)).rejects.toBe(unavailable);
  });

  it('tlink_areq2_a_deleted_file_does_not_exist', async () => {
    const lookups = terminalLinkLookups(
      api({
        getSessionFileMetadata: async (_id, path) =>
          ({ path, status: path === 'gone.rs' ? 'deleted' : 'modified' }) as never,
      }),
    );
    expect(await lookups.fileExists('s', 'gone.rs', undefined)).toBe(false);
    expect(await lookups.fileExists('s', 'kept.rs', undefined)).toBe(true);
  });

  it('tlink_areq2_lookups_carry_label_snapshot_and_location', async () => {
    const requests: unknown[] = [];
    const lookups = terminalLinkLookups(
      api({
        getSession: async id =>
          ({ id, description: ' webui-term@agent-upgrades ' }) as unknown as Session,
        resolveSessionPath: async (id, request) => {
          requests.push([id, request]);
          return {
            resolution: 'unique',
            candidates: [
              {
                path: 'src/lib.rs',
                exists: true,
                is_dir: false,
                modified_in_session: true,
                line: 3,
                col: null,
              },
            ],
          };
        },
      }),
    );
    expect(await lookups.lookupSession('abc')).toEqual({
      id: 'abc',
      label: 'webui-term@agent-upgrades',
    });
    expect(
      await lookups.resolvePath('s', { token: 'src/lib.rs', line: 3, atSnapshot: 'snap-1' }),
    ).toEqual([
      { path: 'src/lib.rs', exists: true, isDir: false, modifiedInSession: true, line: 3 },
    ]);
    expect(requests).toEqual([['s', { token: 'src/lib.rs', line: 3, at_snapshot: 'snap-1' }]]);
  });

  it('tlink_areq9_handle_lookup_answers', async () => {
    const asked: string[] = [];
    const identity = '2e2e2e2e-0000-4000-8000-00000000000a';
    const lookups = terminalLinkLookups(
      api({
        getSession: async id => {
          asked.push(id);
          if (id === 'nixos-ci-bare-002%3Ahub-session-identity%40agent-upgrades') {
            return {
              id: identity,
              description: 'Hub session identity',
              handle: {
                scope: 'host',
                qualifier: 'nixos-ci-bare-002',
                name: 'hub-session-identity@agent-upgrades',
                display: 'nixos-ci-bare-002:hub-session-identity@agent-upgrades',
              },
            } as unknown as Session;
          }
          if (id === 'nixos-ci-bare-004%3Atwin') {
            throw new ApiClientError('ambiguous_session_reference', 409);
          }
          throw new ApiClientError('executor unavailable', 503);
        },
      }),
    );
    expect(
      await lookups.lookupSession('nixos-ci-bare-002:hub-session-identity@agent-upgrades'),
    ).toEqual({
      id: identity,
      label: 'Hub session identity',
      handle: 'nixos-ci-bare-002:hub-session-identity@agent-upgrades',
    });
    // Two live sessions claim the handle: an answer naming neither.
    expect(await lookups.lookupSession('nixos-ci-bare-004:twin')).toBeNull();
    // Anything else is still a failure, asked again later.
    await expect(lookups.lookupSession('nixos-ci-bare-004:down')).rejects.toBeInstanceOf(
      ApiClientError,
    );
    expect(asked).toEqual([
      'nixos-ci-bare-002%3Ahub-session-identity%40agent-upgrades',
      'nixos-ci-bare-004%3Atwin',
      'nixos-ci-bare-004%3Adown',
    ]);
  });
});
