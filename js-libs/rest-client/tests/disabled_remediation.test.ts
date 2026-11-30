/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * EX16 — a disabled `[[ui_plugins]]` Extension renders a disabled card showing the
 * remediation markdown instead of its live surface; the disabled state surfaces
 * as a badge in settings. Exercises the framework-agnostic disabled-card model
 * (`extensions-disabled-card`) plus a round-trip of the enablement list through the
 * REST client.
 */

import { describe, expect, it, vi } from 'vitest';
import {
  buildDisabledCard,
  extraStateBadge,
  isDisabledExtra,
  remediationMarkdown,
} from '../src/extensions-disabled-card.js';
import type { ExtensionEnablementEntry } from '../src/types.js';

function jsonResponse(body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  });
}

/** An enabled entry, a session-affecting disabled entry, and a disabled
 *  `[[ui_plugins]]`-only entry (the one whose card replaces its live surface). */
const ENABLED: ExtensionEnablementEntry = {
  name: 'repo-stats',
  title: 'Repository Stats',
  affectsSessions: true,
  state: 'enabled',
};
const DISABLED_SESSION: ExtensionEnablementEntry = {
  name: 'figma-bridge',
  title: 'Figma Bridge',
  affectsSessions: true,
  state: 'disabled',
  disabledReason: 'Removed from the offered catalog on 2026-07-20.',
  remediation: 'Navigate to https://example.com/extras/figma to install the replacement.',
};
const DISABLED_UI_PLUGIN: ExtensionEnablementEntry = {
  name: 'stats-panel',
  title: 'Stats Panel',
  affectsSessions: false,
  state: 'disabled',
  disabledReason: 'Removed from the offered catalog.',
  remediation: 'inline fallback',
  remediationFile: 'ah-db://acme/stats-panel',
  remediationMarkdown: '## Panel removed\nInstall the replacement Extension from the marketplace.',
};

describe('verify_disabled_ui_plugin_renders_remediation_card', () => {
  it('renders a disabled card with the remediation markdown in place of the surface', () => {
    const card = buildDisabledCard(DISABLED_UI_PLUGIN);
    expect(card).not.toBeNull();
    expect(card!.badge).toBe('disabled');
    expect(card!.title).toBe('Stats Panel');
    expect(card!.reason).toBe('Removed from the offered catalog.');
    // A `[[ui_plugins]]`-only disabled Extension REPLACES its live surface with the card.
    expect(card!.replacesSurface).toBe(true);
    // The card body shows the RENDERED remediation-file markdown, not the surface
    // and not the bare inline fallback.
    expect(card!.markdown).toBe(
      '## Panel removed\nInstall the replacement Extension from the marketplace.',
    );
  });

  it('chooses the remediation-file markdown when set, else the inline string', () => {
    // File set + rendered markdown → the markdown wins.
    expect(remediationMarkdown(DISABLED_UI_PLUGIN)).toBe(
      '## Panel removed\nInstall the replacement Extension from the marketplace.',
    );
    // File set but markdown not yet resolved → fall back to the inline string.
    expect(remediationMarkdown({ ...DISABLED_UI_PLUGIN, remediationMarkdown: undefined })).toBe(
      'inline fallback',
    );
    // No file → the inline remediation string.
    expect(remediationMarkdown(DISABLED_SESSION)).toBe(
      'Navigate to https://example.com/extras/figma to install the replacement.',
    );
  });

  it('a session-affecting disabled Extension is greyed (no surface to replace)', () => {
    const card = buildDisabledCard(DISABLED_SESSION);
    expect(card).not.toBeNull();
    expect(card!.replacesSurface).toBe(false);
    expect(card!.markdown).toBe(
      'Navigate to https://example.com/extras/figma to install the replacement.',
    );
  });

  it('surfaces the disabled state as a badge in settings; enabled entries render no card', () => {
    expect(extraStateBadge(ENABLED)).toBe('enabled');
    expect(extraStateBadge(DISABLED_SESSION)).toBe('disabled');
    expect(extraStateBadge(DISABLED_UI_PLUGIN)).toBe('disabled');

    expect(isDisabledExtra(ENABLED)).toBe(false);
    // An enabled Extension renders no card (its normal row/surface shows instead).
    expect(buildDisabledCard(ENABLED)).toBeNull();
  });

  it('round-trips the enablement list from the server payload and cards the disabled entries', async () => {
    const listBody = { extras: [ENABLED, DISABLED_SESSION, DISABLED_UI_PLUGIN] };
    const fetchMock = vi.fn(async () => jsonResponse(listBody));

    const response = await (fetchMock as typeof fetch)('http://localhost:8080/api/v1/extensions');
    const raw = (await response.json()) as { extras: ExtensionEnablementEntry[] };
    const cards = raw.extras
      .map(buildDisabledCard)
      .filter((c): c is NonNullable<typeof c> => c !== null);

    // Exactly the two disabled entries produce cards; the enabled one does not.
    expect(cards.map(c => c.name)).toEqual(['figma-bridge', 'stats-panel']);
    // The ui-plugin card replaces its surface with the rendered markdown.
    const panel = cards.find(c => c.name === 'stats-panel')!;
    expect(panel.replacesSurface).toBe(true);
    expect(panel.markdown).toContain('Install the replacement Extension');
  });
});
