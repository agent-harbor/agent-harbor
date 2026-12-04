/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * EX17 — verify_per_scope_default_editors_write_db_rows.
 *
 * The per-task / per-workspace / per-repo default editors read a scope's enabled
 * set (`GET /api/v1/extensions/defaults`) and edit it (`PUT /api/v1/extensions/defaults`),
 * writing the org/team/workspace/repo `extensions.<name>.enabled` keys with option
 * overrides and the chosen scope. A disabled Extension in the set renders its EX16
 * remediation card in the editor.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';
import type { ExtensionDefaultsResponse } from '@agent-harbor/rest-client';

const listExtensions = vi.hoisted(() => vi.fn());
const addExtra = vi.hoisted(() => vi.fn());
const removeExtra = vi.hoisted(() => vi.fn());
const getExtensionDefaults = vi.hoisted(() => vi.fn());
const setExtensionDefaults = vi.hoisted(() => vi.fn());
const getUserPreferences = vi.hoisted(() => vi.fn());
const getVoiceTtsBackends = vi.hoisted(() => vi.fn());

vi.mock('~/lib/api', async () => {
  const actual = await vi.importActual<typeof import('@agent-harbor/rest-client')>(
    '@agent-harbor/rest-client',
  );
  return {
    // The real EX16 disabled-card model — the editor surfaces genuine cards.
    buildDisabledCard: actual.buildDisabledCard,
    // The Telemetry and Public Badge tabs' clients (live services); unused here.
    telemetryHealthClient: {},
    telemetryBadgeClient: {},
    apiClient: {
      listExtensions,
      addExtra,
      removeExtra,
      getExtensionDefaults,
      setExtensionDefaults,
      getUserPreferences,
      getVoiceTtsBackends,
    },
  };
});

import Settings from '../settings';

const SCOPE_SET: ExtensionDefaultsResponse = {
  scope: 'org',
  enabled: [
    {
      name: 'figma-wireframing',
      title: 'Figma Wireframing',
      state: 'enabled',
      options: { project: 'storefront' },
    },
    {
      name: 'legacy-linter',
      title: 'Legacy Linter',
      affectsSessions: true,
      state: 'disabled',
      disabledReason: 'Removed from the offered catalog on 2026-07-20.',
      remediation: 'Install repo-stats instead from the marketplace.',
    },
  ],
  effective: [
    { name: 'figma-wireframing', state: 'enabled' },
    { name: 'org-wide-guardrails', state: 'enabled' },
  ],
};

function renderSettings() {
  return render(() => (
    <MetaProvider>
      <Settings initialTab="extensions" />
    </MetaProvider>
  ));
}

describe('verify_per_scope_default_editors_write_db_rows', () => {
  beforeEach(() => {
    listExtensions.mockResolvedValue({ default: [], installed: [], clamped: [] });
    getUserPreferences.mockResolvedValue({});
    getVoiceTtsBackends.mockResolvedValue({
      configSource: 'test',
      defaultTtsEngineId: null,
      engines: [],
    });
    getExtensionDefaults.mockImplementation(async (scope: string) => ({ ...SCOPE_SET, scope }));
    setExtensionDefaults.mockResolvedValue({ scope: 'repo', enabled: [] });
  });

  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('renders a disabled Extension as a remediation card in the editor', async () => {
    renderSettings();

    await waitFor(() => expect(screen.getByTestId('extensions-default-editors')).toBeTruthy());
    // The disabled Extension surfaces as a card (never a silently broken row).
    await waitFor(() => expect(screen.getByTestId('disabled-card-legacy-linter')).toBeTruthy());
    const card = screen.getByTestId('disabled-card-legacy-linter');
    expect(card.textContent).toContain('disabled');
    expect(card.textContent).toContain('Removed from the offered catalog');
    expect(card.textContent).toContain('Install repo-stats instead');
    // The enabled Extension's per-scope option override is shown.
    expect(screen.getByTestId('scope-enabled-set').textContent).toContain('project=storefront');
    // The computed effective union is presented.
    expect(screen.getByTestId('effective-union').textContent).toContain('org-wide-guardrails');
  });

  it('writes the extensions.*.enabled keys with options + scope via the REST client', async () => {
    renderSettings();
    await waitFor(() => expect(screen.getByLabelText('Default editor scope')).toBeTruthy());

    // Pick the repo scope — the edit must carry it through.
    fireEvent.change(screen.getByLabelText('Default editor scope'), {
      target: { value: 'repo' },
    });
    await waitFor(() => expect(getExtensionDefaults).toHaveBeenCalledWith('repo'));

    fireEvent.input(screen.getByLabelText('Extension name to enable'), {
      target: { value: 'repo-stats' },
    });
    fireEvent.input(screen.getByLabelText('Option overrides'), {
      target: { value: 'window=90d, project=storefront' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Enable' }));

    // The enablement write carries the scope AND the structured options override.
    await waitFor(() =>
      expect(setExtensionDefaults).toHaveBeenCalledWith({
        scope: 'repo',
        add: [{ name: 'repo-stats', options: { window: '90d', project: 'storefront' } }],
      }),
    );
  });

  it('removes an Extension from a scope enabled set', async () => {
    renderSettings();
    await waitFor(() => expect(screen.getByLabelText('Disable figma-wireframing')).toBeTruthy());

    fireEvent.click(screen.getByLabelText('Disable figma-wireframing'));

    await waitFor(() =>
      expect(setExtensionDefaults).toHaveBeenCalledWith({
        scope: 'org',
        remove: ['figma-wireframing'],
      }),
    );
  });
});
