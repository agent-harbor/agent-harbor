/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * EX13 — the schema-driven options form renders each option by type
 * (string/bool/int/enum/secret-ref), enforces required + enum constraints, and
 * round-trips the option map through the REST client for a chosen scope.
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import {
  buildOptionsForm,
  validateExtensionOptions,
  isOptionsValid,
  resolveEffectiveOptions,
} from '../src/extensions-options-form.js';
import type {
  ExtensionOptionSchema,
  ExtensionOptionsResponse,
  SetExtensionOptionsRequest,
} from '../src/types.js';

function jsonResponse(body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  });
}

/** A representative `[[options]]` schema exercising every option type. */
const SCHEMA: ExtensionOptionSchema[] = [
  { key: 'window', type: 'string', label: 'Window', default: '7d' },
  { key: 'verbose', type: 'bool', default: 'false' },
  { key: 'depth', type: 'int', required: true },
  { key: 'format', type: 'enum', enum: ['json', 'csv'], default: 'json' },
  { key: 'api-token', type: 'secret-ref', required: true },
];

describe('verify_options_schema_drives_form_and_validation', () => {
  it('renders one typed control per option (string/bool/int/enum/secret-ref)', () => {
    const form = buildOptionsForm(SCHEMA);
    const byKey = Object.fromEntries(form.map(f => [f.key, f]));

    expect(byKey['window'].control).toBe('text');
    expect(byKey['verbose'].control).toBe('checkbox');
    expect(byKey['depth'].control).toBe('number');
    expect(byKey['format'].control).toBe('select');
    expect(byKey['format'].choices).toEqual(['json', 'csv']);
    expect(byKey['api-token'].control).toBe('secret');
    expect(byKey['api-token'].secretRef).toBe(true);

    // Required flags surface for the required fields.
    expect(byKey['depth'].required).toBe(true);
    expect(byKey['api-token'].required).toBe(true);
    expect(byKey['window'].required).toBe(false);
    // The label falls back to the key when unset.
    expect(byKey['verbose'].label).toBe('verbose');
    // exactOptionalPropertyTypes means absent schema metadata stays absent from
    // the renderer model instead of becoming an own property set to undefined.
    expect(byKey['depth']).not.toHaveProperty('description');
    expect(byKey['depth']).not.toHaveProperty('default');
    expect(byKey['depth']).not.toHaveProperty('choices');
  });

  it('enforces required + enum + type constraints', () => {
    // Missing both required options → two errors.
    const missing = validateExtensionOptions(SCHEMA, { window: '90d' });
    expect(isOptionsValid(missing)).toBe(false);
    expect(missing['depth']).toMatch(/required/);
    expect(missing['api-token']).toMatch(/required/);

    // Out-of-enum value + non-integer int → both flagged.
    const bad = validateExtensionOptions(SCHEMA, {
      depth: 'not-an-int',
      format: 'xml',
      'api-token': 'figma-pat',
    });
    expect(bad['depth']).toMatch(/integer/);
    expect(bad['format']).toMatch(/json, csv/);

    // A wrong bool token is flagged.
    const badBool = validateExtensionOptions(SCHEMA, {
      verbose: 'yes',
      depth: '3',
      'api-token': 'figma-pat',
    });
    expect(badBool['verbose']).toMatch(/true.*false/);

    // Unknown key is rejected.
    const unknown = validateExtensionOptions(SCHEMA, {
      depth: '3',
      'api-token': 'figma-pat',
      bogus: 'x',
    });
    expect(unknown['bogus']).toMatch(/unknown option/);

    // A fully valid map produces no errors.
    const ok = validateExtensionOptions(SCHEMA, {
      window: '90d',
      verbose: 'true',
      depth: '5',
      format: 'csv',
      'api-token': 'figma-pat',
    });
    expect(isOptionsValid(ok)).toBe(true);
  });

  it('validates a duration option in the configuration duration syntax', () => {
    const schema: ExtensionOptionSchema[] = [
      { key: 'promotion-check-interval', type: 'duration', default: '30m' },
    ];
    expect(buildOptionsForm(schema)[0].control).toBe('text');
    for (const good of ['45s', '30m', '2h', '1d', '90']) {
      expect(
        isOptionsValid(validateExtensionOptions(schema, { 'promotion-check-interval': good })),
      ).toBe(true);
    }
    for (const bad of ['soon', '30x', '1h30m', '1.5h', '-5m', '30 m']) {
      expect(
        validateExtensionOptions(schema, { 'promotion-check-interval': bad })[
          'promotion-check-interval'
        ],
      ).toMatch(/duration/);
    }
  });

  it('resolves effective options: default < stored < per-task', () => {
    const resolved = resolveEffectiveOptions(
      SCHEMA,
      { window: '90d', depth: '10', 'api-token': 'figma-pat' }, // stored scope
      { window: '30d' }, // per-task override
    );
    // per-task wins over stored.
    expect(resolved['window']).toBe('30d');
    // stored wins over default.
    expect(resolved['depth']).toBe('10');
    // default filled where neither stored nor per-task set it.
    expect(resolved['format']).toBe('json');
    expect(resolved['verbose']).toBe('false');
    expect(resolved['api-token']).toBe('figma-pat');
  });

  it('round-trips the option map through the REST client for a chosen scope', async () => {
    const request: SetExtensionOptionsRequest = {
      scope: 'workspace',
      options: { window: '90d', depth: '5', format: 'csv', 'api-token': 'figma-pat' },
    };
    const responseBody: ExtensionOptionsResponse = {
      name: 'repo-stats',
      schema: SCHEMA,
      stored: { workspace: request.options },
      resolved: {
        window: '90d',
        verbose: 'false',
        depth: '5',
        format: 'csv',
        'api-token': 'figma-pat',
      },
    };
    const fetchMock = vi.fn(async () => jsonResponse(responseBody));
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    const response = await client.setExtensionOptions('repo-stats', request);

    expect(response).toEqual(responseBody);
    // Written via PUT to the per-Extension options endpoint, carrying scope + map.
    const [url, init] = fetchMock.mock.calls[0]!;
    expect(url).toBe('http://localhost:8080/api/v1/extensions/repo-stats/options');
    expect((init as RequestInit).method).toBe('PUT');
    expect(JSON.parse((init as RequestInit).body as string)).toEqual(request);

    // Validate the round-tripped map against the schema before it is stored: a
    // secret-ref carries only the vault credential REFERENCE, never a secret.
    expect(isOptionsValid(validateExtensionOptions(SCHEMA, request.options))).toBe(true);
    expect(request.options['api-token']).toBe('figma-pat');
  });
});
