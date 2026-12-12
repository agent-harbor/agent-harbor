// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The l10n plugin is registered in webui/app's tests (vitest.config.ts, as in
 * app.config.ts and Storybook; specs/Localization.md § WebUI): a source-text
 * message in app code compiles, where without the plugin `t` throws
 * "not compiled".
 */

import { describe, expect, it } from 'vitest';

import { format, t } from '@agent-harbor/webui-shared/l10n';

describe('l10n plugin in webui/app', () => {
  it('compiles t`…` in app code', () => {
    const user = 'Ana';
    expect(format(t`${user} replied`)).toBe('Ana replied');
  });
});
