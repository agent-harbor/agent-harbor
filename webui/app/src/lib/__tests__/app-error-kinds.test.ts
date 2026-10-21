/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the error classification the application boundary renders from.
 *
 * The two non-bug kinds are pinned against the exact text the browser and the
 * REST client produce, because that text is the only signal available.
 */

import { describe, expect, it } from 'vitest';

import { classifyAppError, describeAppError, isStaleAssetError } from '../app-error-kinds';

/** The message Chrome logs when a CDN answers a missing chunk with the SPA shell. */
const PRODUCTION_MIME_MESSAGE =
  'Failed to load module script: Expected a JavaScript-or-Wasm module script but the server ' +
  'responded with a MIME type of "text/html". Strict MIME type checking is enforced for module ' +
  'scripts per HTML spec.';

describe('classifyAppError', () => {
  it('classifies an unauthenticated API failure', () => {
    const error = Object.assign(new Error('Unauthorized: missing session'), {
      name: 'ApiClientError',
      status: 401,
    });

    expect(classifyAppError(error)).toBe('unauthenticated');
  });

  it('classifies the stale-deployment MIME failure seen in production', () => {
    expect(classifyAppError(new TypeError(PRODUCTION_MIME_MESSAGE))).toBe('stale-assets');
  });

  it('classifies a failed dynamic import', () => {
    expect(
      classifyAppError(
        new TypeError('Failed to fetch dynamically imported module: https://example.test/a.js'),
      ),
    ).toBe('stale-assets');
  });

  it('leaves every other failure unclassified so it is reported verbatim', () => {
    const serverError = Object.assign(new Error('Internal Server Error: database is down'), {
      name: 'ApiClientError',
      status: 500,
    });

    expect(classifyAppError(serverError)).toBe('unknown');
    expect(classifyAppError(new Error('cannot read properties of undefined'))).toBe('unknown');
    expect(classifyAppError(undefined)).toBe('unknown');
  });
});

describe('isStaleAssetError', () => {
  it('matches regardless of message casing', () => {
    expect(isStaleAssetError(PRODUCTION_MIME_MESSAGE.toUpperCase())).toBe(true);
  });

  it('does not match an unrelated type error', () => {
    expect(isStaleAssetError(new TypeError('x is not a function'))).toBe(false);
  });
});

describe('describeAppError', () => {
  it('reports the error message so genuine failures stay diagnosable', () => {
    expect(describeAppError(new Error('Internal Server Error: database is down'))).toBe(
      'Internal Server Error: database is down',
    );
  });

  it('never renders an empty explanation', () => {
    expect(describeAppError(new Error(''))).toBe('An unknown error occurred.');
    expect(describeAppError(null)).toBe('An unknown error occurred.');
    expect(describeAppError({ code: 7 })).toBe('[object Object]');
  });
});
