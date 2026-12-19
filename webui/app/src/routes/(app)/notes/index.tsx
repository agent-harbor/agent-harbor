/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/notes`, the list of rough notes (specs/WebUI-PRD.md WNOTES-AREQ1), a
 * browse page: the status choice is kept in the URL as `?status=`, the
 * focused note as `?note=<id>` (the right sidebar shows it). The route only
 * wires the page's services and the router's query into its ViewModel
 * (WTA-AREQ4).
 */

import { useSearchParams } from '@solidjs/router';
import type { JSX } from 'solid-js';

import { NotesPageView } from '../../../pages/notes/NotesPageView';
import { createNotesPageVM } from '../../../pages/notes/notes-page-vm';
import { useNotesPageServices } from '../../../pages/notes/notes-services-context';

export default function NotesRoute(): JSX.Element {
  const [params] = useSearchParams<{ status?: string; note?: string }>();
  const vm = createNotesPageVM(useNotesPageServices(), {
    status: typeof params.status === 'string' ? params.status : undefined,
    note: () => (typeof params.note === 'string' && params.note !== '' ? params.note : undefined),
  });
  return <NotesPageView vm={vm} />;
}
