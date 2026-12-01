/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/notes/new`, the rough-note capture (specs/Phone-PWA.md § Voice Notes on
 * the Phone). The manifest's "New voice note" shortcut opens it as
 * `/notes/new?source=shortcut`. The route only wires the page's services into
 * its ViewModel (WTA-AREQ4).
 */

import { useSearchParams } from '@solidjs/router';
import type { JSX } from 'solid-js';

import { NewNotePageView } from '../../../pages/notes/NewNotePageView';
import { createNewNotePageVM } from '../../../pages/notes/new-note-page-vm';
import { useNewNotePageServices } from '../../../pages/notes/services-context';

export default function NewNoteRoute(): JSX.Element {
  const [params] = useSearchParams();
  const source = params['source'];
  const vm = createNewNotePageVM(useNewNotePageServices(), {
    source: typeof source === 'string' ? source : undefined,
  });
  return <NewNotePageView vm={vm} />;
}
