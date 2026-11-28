/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Settings page stories and the Extensions default editors' stories render
 * over the stand-in services (WTA-AREQ5, WTA-AREQ10): no request leaves the
 * story, the page's tab row is there, and the editors show the stand-in's
 * `org` scope.
 */

import { cleanup, render, screen } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { MetaProvider } from '@solidjs/meta';
import type { JSX } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import * as extrasStories from '../ExtensionsDefaultEditors.stories';
import * as settingsStories from '../SettingsPage.stories';

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

interface StoryLike {
  render?: (args: Record<string, unknown>, context: unknown) => JSX.Element;
}

function renderStory(story: StoryLike) {
  // A request leaving the story fails the test: the stand-ins answer everything.
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL) => {
      throw new Error(`a story reached the network: ${String(input)}`);
    }),
  );
  const history = createMemoryHistory();
  history.set({ value: '/settings' });
  render(() => (
    <MetaProvider>
      <MemoryRouter history={history}>
        <Route path="*" component={() => story.render!({}, {})} />
      </MemoryRouter>
    </MetaProvider>
  ));
}

describe('the Settings stories run over the stand-ins', () => {
  for (const name of ['Default', 'AgentSettings', 'VoiceSettings'] as const) {
    it(`${name}: the page with its tab row`, async () => {
      renderStory((settingsStories as unknown as Record<string, StoryLike>)[name]!);
      expect(await screen.findByRole('tablist', { name: 'Settings tabs' })).toBeTruthy();
    });
  }

  it('the Extensions default editors show the stand-in org scope', async () => {
    renderStory(extrasStories.Default as StoryLike);
    expect(await screen.findByText('Spec Review')).toBeTruthy();
  });
});
