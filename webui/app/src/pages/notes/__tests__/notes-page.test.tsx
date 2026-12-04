/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Notes page View over its ViewModel (specs/WebUI-PRD.md WNOTES-AREQ1):
 * what each note shows, the status choice, and delete with its confirmation.
 *
 * Mock justification: the notes API is the in-memory stand-in of
 * `stand-ins/notes.ts` (WTA-AREQ4, services only); the real routes are
 * exercised by the phone e2e suite.
 */

import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import { createStandInNotesListServices } from '../../../stand-ins/notes';
import { NotesPageView } from '../NotesPageView';
import { createNotesPageVM } from '../notes-page-vm';

afterEach(cleanup);

function show(options: Parameters<typeof createStandInNotesListServices>[0] = {}) {
  const statusParams: string[] = [];
  const history = createMemoryHistory();
  history.set({ value: '/notes' });
  render(() => (
    <MemoryRouter history={history}>
      <Route
        path="/notes"
        component={() => (
          <NotesPageView
            vm={createNotesPageVM(
              {
                ...createStandInNotesListServices(options),
                setStatusParam: s => void statusParams.push(s),
              },
              {},
            )}
          />
        )}
      />
    </MemoryRouter>
  ));
  return { statusParams };
}

describe('NotesPageView', () => {
  it("shows each note's lines: age, surface, page in focus, secrets removed, a failure", async () => {
    show();
    const items = await screen.findAllByTestId('notes-item');
    expect(items).toHaveLength(3);
    const [plain, withContext, failed] = items as [HTMLElement, HTMLElement, HTMLElement];
    expect(within(plain).getByTestId('notes-item-transcript').textContent).toContain(
      'nightly backup',
    );
    expect(within(plain).getByText(/3h ago/)).toBeTruthy();
    expect(within(plain).getByTestId('notes-item-surface').textContent).toBe('phone-app');
    expect(within(plain).queryByTestId('notes-item-context')).toBeNull();
    const link = within(withContext).getByTestId('notes-item-context');
    expect(link.getAttribute('href')).toBe('/tasks/stand-in-task');
    expect(within(withContext).getByTestId('notes-item-redactions').textContent).toBe(
      '1 secret removed',
    );
    expect(within(failed).getByTestId('notes-item-failed').textContent).toBe(
      "Couldn't transcribe this note: the transcription service did not answer",
    );
    expect(within(failed).queryByTestId('notes-item-transcript')).toBeNull();
    expect(within(plain).getByTestId('notes-item-audio')).toBeTruthy();
  });

  it('switches to All, which shows the note whose audio is gone, and records the choice', async () => {
    const { statusParams } = show();
    await screen.findAllByTestId('notes-item');
    expect(screen.getByTestId('notes-status-unreviewed').getAttribute('aria-pressed')).toBe('true');
    fireEvent.click(screen.getByTestId('notes-status-all'));
    await waitFor(() => expect(screen.getAllByTestId('notes-item')).toHaveLength(4));
    expect(screen.getByTestId('notes-status-all').getAttribute('aria-pressed')).toBe('true');
    expect(screen.getByTestId('notes-item-no-audio').textContent).toBe('Audio no longer kept');
    expect(statusParams).toEqual(['all']);
  });

  it('deletes a note only after its confirmation; Keep leaves it', async () => {
    show();
    const [first] = await screen.findAllByTestId('notes-item');
    fireEvent.click(within(first!).getByTestId('notes-item-delete'));
    fireEvent.click(within(first!).getByTestId('notes-item-delete-cancel'));
    expect(screen.getAllByTestId('notes-item')).toHaveLength(3);
    fireEvent.click(within(first!).getByTestId('notes-item-delete'));
    fireEvent.click(within(first!).getByTestId('notes-item-delete-confirm'));
    await waitFor(() => expect(screen.getAllByTestId('notes-item')).toHaveLength(2));
  });

  it('says when the list cannot be read, and offers Retry', async () => {
    show({ failList: true });
    expect((await screen.findByTestId('notes-error')).textContent).toContain('HTTP 503');
    expect(screen.getByTestId('notes-retry')).toBeTruthy();
  });

  it('says there are no unreviewed notes, and offers to record one', async () => {
    show({ notes: [] });
    expect((await screen.findByTestId('notes-empty')).textContent).toBe('No unreviewed notes');
    expect(screen.getByTestId('notes-record').getAttribute('href')).toBe('/notes/new?from=/notes');
  });
});
