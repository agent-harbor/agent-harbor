/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The admin and portal page stories render the production page Views over
 * the stand-in APIs (WTA-AREQ5, WTA-AREQ10): no request leaves the story,
 * and each page shows the stand-in's data, not an error or the "not
 * available on this server" note.
 */

import { cleanup, render, screen } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { MetaProvider } from '@solidjs/meta';
import type { JSX } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import * as admin from '../pages/Admin.stories';
import * as portal from '../pages/Portal.stories';

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

interface StoryLike {
  render?: (args: Record<string, unknown>, context: unknown) => JSX.Element;
}

function renderStory(story: StoryLike) {
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL) => {
      throw new Error(`a story reached the network: ${String(input)}`);
    }),
  );
  const history = createMemoryHistory();
  history.set({ value: '/portal' });
  render(() => (
    <MetaProvider>
      <MemoryRouter history={history}>
        <Route path="*" component={() => story.render!({}, {})} />
      </MemoryRouter>
    </MetaProvider>
  ));
}

const expected: Record<string, RegExp> = {
  'admin Dashboard': /Globex Industries/,
  'admin Tenants': /Initech/,
  'admin AuditLogs': /\/etc\/passwd/,
  'portal Dashboard': /Acme Corporation/,
  'portal ApiKeys': /CI\/CD Pipeline/,
  'portal Documentation': /API/,
  'portal Support': /Subject/i,
};

describe('the admin and portal stories run over the stand-ins', () => {
  for (const [file, stories] of Object.entries({ admin, portal }) as [
    string,
    Record<string, StoryLike>,
  ][]) {
    for (const [name, story] of Object.entries(stories)) {
      if (name === 'default' || typeof story.render !== 'function') continue;
      it(`${file} ${name}`, async () => {
        renderStory(story);
        expect((await screen.findAllByText(expected[`${file} ${name}`]!)).length).toBeGreaterThan(
          0,
        );
        expect(document.body.textContent).not.toMatch(/not available on this server/i);
      });
    }
  }
});
