/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/notes/new`, the rough-note capture (specs/Phone-PWA.md § Voice Notes on
 * the Phone). The manifest's "New voice note" shortcut opens it as
 * `/notes/new?source=shortcut`.
 */

import { useSearchParams } from '@solidjs/router';
import type { JSX } from 'solid-js';

import { NewNotePage } from '../../../components/notes/NewNotePage';

export default function NewNoteRoute(): JSX.Element {
  const [params] = useSearchParams();
  const surface = params['source'] === 'shortcut' ? 'phone-shortcut' : 'phone-app';
  return <NewNotePage surface={surface} />;
}
