/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the `/notes/new` page's services (WTA-AREQ4): the browser's
 * microphone, the phone's note queue (IndexedDB) and its upload to the hub,
 * the clock and a timer, unless a provider (a test, a story) supplies others.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { uploadNowOrLater } from '../../lib/notes/background-upload';
import { createIndexedDbNoteStore } from '../../lib/notes/note-queue';
import { startBrowserVoiceCapture } from '../../lib/voice/audio-capture';
import type { NewNotePageServices } from './new-note-page-vm';

const NewNotePageServicesContext = createContext<NewNotePageServices>();

export function NewNotePageServicesProvider(props: {
  services: NewNotePageServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <NewNotePageServicesContext.Provider value={props.services}>
      {props.children}
    </NewNotePageServicesContext.Provider>
  );
}

/** The browser's services. The note queue opens IndexedDB on first use. */
function liveServices(): NewNotePageServices {
  const store = createIndexedDbNoteStore();
  return {
    startCapture: options => startBrowserVoiceCapture(options),
    store,
    // Now, or by the worker once the network returns.
    upload: () => uploadNowOrLater(store),
    now: () => Date.now(),
    newId: () => crypto.randomUUID(),
    vibrate: ms => {
      // Not every browser has it (iOS Safari does not).
      if (typeof navigator.vibrate === 'function') navigator.vibrate(ms);
    },
    every: (ms, fn) => {
      const timer = setInterval(fn, ms);
      return () => clearInterval(timer);
    },
  };
}

/** The provided services, or the browser's. Call inside a component. */
export function useNewNotePageServices(): NewNotePageServices {
  return useContext(NewNotePageServicesContext) ?? liveServices();
}
