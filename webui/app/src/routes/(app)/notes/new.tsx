/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/notes/new`, the rough-note capture (specs/Phone-PWA.md § Voice Notes on
 * the Phone). The manifest's "New voice note" shortcut opens it as
 * `/notes/new?source=shortcut`; an in-app link passes the page in focus as
 * `?from=<path>`. The route only wires the page's services into its
 * ViewModel (WTA-AREQ4).
 */

import { useSearchParams } from '@solidjs/router';
import type { JSX } from 'solid-js';

import { NewNotePageView } from '../../../pages/notes/NewNotePageView';
import { createNewNotePageVM } from '../../../pages/notes/new-note-page-vm';
import { useNewNotePageServices } from '../../../pages/notes/services-context';

export default function NewNoteRoute(): JSX.Element {
  const [params] = useSearchParams();
  const param = (name: string) => {
    const value = params[name];
    return typeof value === 'string' ? value : undefined;
  };
  const vm = createNewNotePageVM(useNewNotePageServices(), {
    source: param('source'),
    // The page in focus, from an in-app link to `/notes/new?from=<path>`.
    from: param('from'),
  });
  return <NewNotePageView vm={vm} />;
}
