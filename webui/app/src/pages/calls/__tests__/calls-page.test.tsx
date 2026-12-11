/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/calls` (WebUI-PRD.md WCALL-AREQ7): the page reads the records and shows the
 * history; a "was this urgent?" answer is sent and shown, and a failed one says
 * so and leaves the question; a list that cannot be read offers to try again.
 * Mocks: the page's services stand-in (stand-ins/calls.ts), since the unit is
 * the page; the client and the hub are tested in rest-client and ah-rest-server.
 */

import { MetaProvider } from '@solidjs/meta';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import type { VoiceUrgentMark } from '@agent-harbor/rest-client';

import { createStandInCallsPageServices } from '../../../stand-ins/calls';
import { CallsPageView } from '../CallsPageView';
import { createCallsPageVM } from '../calls-page-vm';

afterEach(cleanup);

function show(options: Parameters<typeof createStandInCallsPageServices>[0] = {}) {
  const history = createMemoryHistory();
  history.set({ value: '/calls' });
  render(() => (
    <MetaProvider>
      <MemoryRouter history={history}>
        <Route
          path="/calls"
          component={() => (
            <CallsPageView
              vm={createCallsPageVM(createStandInCallsPageServices(options), {
                sidebars: { left: false, right: false },
              })}
            />
          )}
        />
      </MemoryRouter>
    </MetaProvider>
  ));
}

describe('/calls (WCALL-AREQ7)', () => {
  it('shows the history once the records are read', async () => {
    show();
    await waitFor(() => expect(screen.getAllByTestId('call-history-row')).toHaveLength(5));
    expect(screen.queryByTestId('calls-loading')).toBeNull();
  });

  it('sends a "was this urgent?" answer and shows it', async () => {
    const marks: Array<[string, VoiceUrgentMark]> = [];
    show({ marks });
    const ask = await screen.findByTestId('call-history-ask-mark');
    fireEvent.click(within(ask).getByRole('button', { name: 'Yes' }));
    await waitFor(() => expect(screen.queryByTestId('call-history-ask-mark')).toBeNull());
    expect(marks).toEqual([['urgent-answered', 'yes']]);
    expect(screen.getByText('You marked it urgent')).toBeTruthy();
  });

  it('says a failed mark was not saved, and asks again', async () => {
    show({ markFails: true });
    const ask = await screen.findByTestId('call-history-ask-mark');
    fireEvent.click(within(ask).getByRole('button', { name: 'No' }));
    expect(await screen.findByTestId('calls-mark-error')).toBeTruthy();
    expect(screen.getByTestId('call-history-ask-mark')).toBeTruthy();
  });

  it('offers to try again when the records cannot be read', async () => {
    show({ listFails: true });
    expect(await screen.findByTestId('calls-error')).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Try again' })).toBeTruthy();
  });
});
