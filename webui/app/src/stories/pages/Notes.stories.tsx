/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The notes pages, each the production View and ViewModel over the stand-in
 * services (WTA-AREQ5), in the app frame: `/notes/new`, the rough-note
 * capture (specs/Phone-PWA.md § Voice Notes on the Phone), on the two phones
 * of WUI-PHONE-AREQ1 with their safe areas shown; and `/notes`, the list of
 * notes (specs/WebUI-PRD.md WNOTES-AREQ1).
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, screen, userEvent, within } from 'storybook/test';

import { NewNotePageView } from '../../pages/notes/NewNotePageView';
import { createNewNotePageVM } from '../../pages/notes/new-note-page-vm';
import { NotesPageView } from '../../pages/notes/NotesPageView';
import { createNotesPageVM } from '../../pages/notes/notes-page-vm';
import { createStandInNotesListServices, createStandInNotesServices } from '../../stand-ins/notes';
import { AppPageFrame } from '../app-page-frame';
import { StorybookProviders } from '../MockProviders';
import { phoneStory } from '../phone-frame';

function page() {
  const vm = createNewNotePageVM(createStandInNotesServices(), { source: 'shortcut' });
  return (
    <StorybookProviders>
      <AppPageFrame title="Voice note">
        <NewNotePageView vm={vm} />
      </AppPageFrame>
    </StorybookProviders>
  );
}

const meta = {
  title: 'Pages/Notes',
  component: NewNotePageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof NewNotePageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** Ready to record, opened from the shortcut, on an iPhone 13. */
export const NewNoteIPhone: Story = { render: () => page(), ...phoneStory('iphone13') };

/** The same on a Pixel 7. */
export const NewNotePixel: Story = { render: () => page(), ...phoneStory('pixel7') };

/** The `/notes` list over the stand-in drafts; the URL is not touched. */
function listPage(
  options: Parameters<typeof createStandInNotesListServices>[0] = {},
  status?: string,
) {
  const vm = createNotesPageVM(
    { ...createStandInNotesListServices(options), setStatusParam: () => undefined },
    { status },
  );
  return (
    <StorybookProviders>
      <AppPageFrame title="Notes">
        <NotesPageView vm={vm} />
      </AppPageFrame>
    </StorybookProviders>
  );
}

/**
 * The unreviewed notes: one plain, one with its page in focus and a secret
 * removed, one whose transcription failed.
 */
export const List: Story = {
  render: () => listPage(),
  play: async () => {
    const items = await screen.findAllByTestId('notes-item');
    await expect(items).toHaveLength(3);
    await expect(within(items[1]!).getByTestId('notes-item-redactions')).toHaveTextContent(
      '1 secret removed',
    );
    await expect(within(items[2]!).getByTestId('notes-item-failed')).toHaveTextContent(
      "Couldn't transcribe this note",
    );
  },
};

/** All notes, with an older reviewed one whose audio is no longer kept. */
export const AllWithAudioGone: Story = {
  render: () => listPage({}, 'all'),
  play: async () => {
    await expect(await screen.findAllByTestId('notes-item')).toHaveLength(4);
    await expect(screen.getByTestId('notes-item-no-audio')).toBeVisible();
  },
};

/** Delete asks once, then the note leaves the list. */
export const DeleteConfirm: Story = {
  render: () => listPage(),
  play: async () => {
    const [first] = await screen.findAllByTestId('notes-item');
    await userEvent.click(within(first!).getByTestId('notes-item-delete'));
    await expect(within(first!).getByText('Delete this note and its audio?')).toBeVisible();
  },
};

/** A delete the hub refused: the note stays and says so. */
export const DeleteFails: Story = {
  render: () => listPage({ failDelete: true }),
  play: async () => {
    const [first] = await screen.findAllByTestId('notes-item');
    await userEvent.click(within(first!).getByTestId('notes-item-delete'));
    await userEvent.click(within(first!).getByTestId('notes-item-delete-confirm'));
    await expect(await screen.findByTestId('notes-item-delete-error')).toBeVisible();
    await expect(screen.getAllByTestId('notes-item')).toHaveLength(3);
  },
};

/** No unreviewed notes. */
export const Empty: Story = {
  render: () => listPage({ notes: [] }),
  play: async () => {
    await expect(await screen.findByTestId('notes-empty')).toHaveTextContent('No unreviewed notes');
  },
};

/** The list could not be read. */
export const LoadFails: Story = {
  render: () => listPage({ failList: true }),
  play: async () => {
    await expect(await screen.findByTestId('notes-error')).toBeVisible();
    await expect(screen.getByTestId('notes-retry')).toBeVisible();
  },
};

/** The list on a Pixel 7 (WUI-PHONE-AREQ1). */
export const ListPixel: Story = { render: () => listPage(), ...phoneStory('pixel7') };

/** The list on an iPhone 13. */
export const ListIPhone: Story = { render: () => listPage(), ...phoneStory('iphone13') };
