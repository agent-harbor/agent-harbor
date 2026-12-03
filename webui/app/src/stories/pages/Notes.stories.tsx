/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/notes/new`, the rough-note capture (specs/Phone-PWA.md § Voice Notes on
 * the Phone): the production View and ViewModel over the stand-in services
 * (WTA-AREQ5), in the app frame, on the two phones of WUI-PHONE-AREQ1 with
 * their safe areas shown.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { NewNotePageView } from '../../pages/notes/NewNotePageView';
import { createNewNotePageVM } from '../../pages/notes/new-note-page-vm';
import { createStandInNotesServices } from '../../stand-ins/notes';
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
