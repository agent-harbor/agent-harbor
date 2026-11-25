/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The hosted auth page stories run over the stand-ins (WTA-AREQ5,
 * WTA-AREQ10): each renders its page with no request leaving the story, and
 * each play function reaches the state it names.
 */

import { cleanup, render } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { MetaProvider } from '@solidjs/meta';
import type { JSX } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import * as device from '../auth/DeviceVerificationPage.stories';
import * as invite from '../auth/InviteAcceptPage.stories';
import * as verify from '../auth/VerifyEmailPage.stories';

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

interface StoryLike {
  render?: (args: Record<string, unknown>, context: unknown) => JSX.Element;
  play?: (context: { canvasElement: HTMLElement }) => Promise<void>;
}

const files = { device, invite, verify } as unknown as Record<string, Record<string, StoryLike>>;

describe('the hosted auth stories run over the stand-ins', () => {
  for (const [file, stories] of Object.entries(files)) {
    for (const [name, story] of Object.entries(stories)) {
      if (name === 'default' || typeof story.render !== 'function') continue;
      it(`${file} ${name}`, async () => {
        vi.stubGlobal(
          'fetch',
          vi.fn(async (input: RequestInfo | URL) => {
            throw new Error(`a story reached the network: ${String(input)}`);
          }),
        );
        const history = createMemoryHistory();
        history.set({ value: '/auth' });
        const { container } = render(() => (
          <MetaProvider>
            <MemoryRouter history={history}>
              <Route path="*" component={() => story.render!({}, {})} />
            </MemoryRouter>
          </MetaProvider>
        ));
        // The page, not the upgrade note of a deployment without auth.
        await vi.waitFor(() => expect(container.querySelector('h1')).not.toBeNull());
        expect(container.textContent).not.toMatch(/upgrade/i);
        if (story.play) await story.play({ canvasElement: container as HTMLElement });
      });
    }
  }
});
