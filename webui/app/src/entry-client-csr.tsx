/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * CSR-only entry point for Electron integration.
 *
 * Unlike the default entry-client.tsx which uses SolidStart's mount() function
 * (which tries to hydrate from server-rendered content), this entry point uses
 * SolidJS's render() directly for pure client-side rendering.
 *
 * This avoids the "Cannot read properties of undefined (reading 'done')" error
 * that occurs when hydrate() is called without server-rendered content.
 */

// @refresh reload
import 'solid-devtools';
import { render } from 'solid-js/web';
import { StartClient } from '@solidjs/start/client';

import { uploadNowOrLater } from './lib/notes/background-upload';
import { watchOnScreenKeyboard } from './lib/keyboard';
import { createIndexedDbNoteStore } from './lib/notes/note-queue';
import { appInstallOffer } from './lib/pwa/install-offer';
import { registerServiceWorker } from './lib/pwa/register-service-worker';
import { applyWindowControls } from './lib/window-controls';

// The OS window controls' safe area (the desktop app on every OS: the
// controls overlay a corner of the window), before the first render, so the
// top bars never lay out under them.
applyWindowControls();

// Listen for Chrome's install prompt from the start: it can fire before the
// shell that shows the install banner mounts (specs/Phone-PWA.md § Installing).
appInstallOffer();

// On a phone, the bottom band steps aside while the on-screen keyboard is up
// (WUI-PHONE-AREQ1); a desktop has no visualViewport resize from a keyboard.
watchOnScreenKeyboard();

// Initialize _$HY to prevent hydration errors
// This tells SolidJS that we're in CSR mode with no hydration data
if (typeof globalThis._$HY === 'undefined') {
  globalThis._$HY = {
    done: true, // Mark as done so no hydration is attempted
    completed: new Set(),
    events: [],
    r: {}, // Empty registry
  };
}

// Use render() instead of mount() for pure CSR
render(() => <StartClient />, document.getElementById('app')!);

// The installable app's worker (specs/Phone-PWA.md § The Service Worker), after
// the first render so it never delays the page. Skipped in Electron and outside
// a secure context.
void registerServiceWorker();

// Rough notes left on the phone (recorded offline, or the app closed before
// the hub acknowledged them) go up at launch and whenever the network returns
// (specs/Phone-PWA.md § Voice Notes on the Phone). Not in the desktop app,
// which records no notes of its own; and a browser without IndexedDB has none.
const hostConfig = (globalThis as { agentHarborConfig?: { isElectron?: boolean } })
  .agentHarborConfig;
if (!hostConfig?.isElectron && globalThis.indexedDB) {
  const notes = createIndexedDbNoteStore();
  const uploadNotes = () => void uploadNowOrLater(notes).catch(() => undefined);
  uploadNotes();
  window.addEventListener('online', uploadNotes);
}
