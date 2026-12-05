/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/notes`, the list of rough notes (specs/WebUI-PRD.md WNOTES-AREQ1). The
 * status choice is kept in the URL as `?status=`. The route only wires the
 * page's services into its ViewModel (WTA-AREQ4).
 */

import { useSearchParams } from '@solidjs/router';
import type { JSX } from 'solid-js';

import { NotesPageView } from '../../../pages/notes/NotesPageView';
import { createNotesPageVM } from '../../../pages/notes/notes-page-vm';
import { useNotesPageServices } from '../../../pages/notes/notes-services-context';

export default function NotesRoute(): JSX.Element {
  const [params, setParams] = useSearchParams();
  const status = typeof params['status'] === 'string' ? params['status'] : undefined;
  const vm = createNotesPageVM(
    // Replace, not push: the choice is a view of one page, not a step back.
    {
      ...useNotesPageServices(),
      setStatusParam: next => setParams({ status: next }, { replace: true }),
    },
    { status },
  );
  return <NotesPageView vm={vm} />;
}
