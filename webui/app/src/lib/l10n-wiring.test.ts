// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The l10n plugin is registered in webui/app's tests (vitest.config.ts, as in
 * app.config.ts and Storybook; specs/Localization.md § WebUI): a source-text
 * message in app code compiles, where without the plugin `t` throws
 * "not compiled".
 */

import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

import { describe, expect, it } from 'vitest';

import { format, t } from '@agent-harbor/webui-shared/l10n';

describe('l10n plugin in webui/app', () => {
  it('compiles t`…` in app code', () => {
    const user = 'Ana';
    expect(format(t`${user} replied`)).toBe('Ana replied');
  });

  it('wires the request locale into the app root and the document shell', () => {
    // A source check (fleet-review-2, review-l10n-ah-webui-part4d Low): the
    // app root provides the localizer, and <html lang dir> comes from the
    // request, not a fixed "en".
    const source = (file: string) => readFileSync(resolve(__dirname, '..', file), 'utf8');
    const app = source('app.tsx');
    expect(app).toContain('<L10nProvider localizer={l10n}>');
    expect(app).toContain('localizerForRequest(event.request.headers, appCatalogs)');
    const shell = source('entry-server.tsx');
    expect(shell).toContain('<html {...documentLocale()}>');
    expect(shell).not.toMatch(/<html lang="en"/);
    // Hydration uses the server's language and the same catalogs; the saved
    // choice and its account sync start once hydrated.
    expect(source('entry-client.tsx')).toContain(
      "setLocale([document.documentElement.lang || 'en'], appCatalogs)",
    );
    expect(app).toContain(
      'onCleanup(startLocaleWithAccount(createLiveLocalePreferenceService(apiClient)))',
    );
  });
});
