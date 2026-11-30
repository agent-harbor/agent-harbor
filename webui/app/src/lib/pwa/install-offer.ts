/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The install offer (specs/Phone-PWA.md § Installing): what the WebUI offers a
 * phone's browser so that the user installs it as an app.
 *
 * - Android (Chrome) fires `beforeinstallprompt` when the app is installable.
 *   The offer keeps that event (and cancels Chrome's own mini bar) so the
 *   banner's Install button can show Chrome's prompt
 *   (https://web.dev/articles/customize-install).
 * - iOS has no prompt, so the offer is the guide: Share, then Add to Home
 *   Screen.
 * - Nothing is offered in the installed app (display mode `standalone`, or
 *   `navigator.standalone` on iOS), in the desktop app, off a touch screen, or
 *   after "Not now", which this browser remembers in its local storage.
 *
 * The decision ({@link installOffer}) is a pure function; {@link createInstallOffer}
 * wires it to a window and is started once, at boot, because Chrome may fire
 * `beforeinstallprompt` before any component that shows the banner mounts.
 */

import { createSignal, type Accessor } from 'solid-js';

/** What the banner shows: nothing, Chrome's prompt, or the iOS guide. */
export type InstallOfferKind = 'none' | 'prompt' | 'ios-guide';

/** Everything the decision depends on. */
export interface InstallOfferInputs {
  /** A touch screen (`pointer: coarse`): the offer is for phones. */
  touchPhone: boolean;
  /** Already the installed app. */
  standalone: boolean;
  /** The desktop (Electron) app, which is installed already. */
  electron: boolean;
  /** iOS or iPadOS, where installing is Share → Add to Home Screen. */
  ios: boolean;
  /** Chrome fired `beforeinstallprompt` and its prompt is still unused. */
  promptAvailable: boolean;
  /** The user chose "Not now" on this browser. */
  dismissed: boolean;
}

/** The offer for these inputs (specs/Phone-PWA.md § Installing). */
export function installOffer(inputs: InstallOfferInputs): InstallOfferKind {
  if (!inputs.touchPhone || inputs.standalone || inputs.electron || inputs.dismissed) return 'none';
  if (inputs.promptAvailable) return 'prompt';
  if (inputs.ios) return 'ios-guide';
  return 'none';
}

/**
 * Whether this browser runs on iOS or iPadOS. iPadOS 13+ Safari reports a Mac
 * user agent by default, so a "Macintosh" with a touch screen is an iPad
 * (Macs have no touch screen).
 */
export function isIosDevice(userAgent: string, maxTouchPoints: number): boolean {
  if (/iPhone|iPad|iPod/.test(userAgent)) return true;
  return /Macintosh/.test(userAgent) && maxTouchPoints > 1;
}

/** Local-storage key of "Not now". */
export const INSTALL_DISMISSED_KEY = 'ah.pwa.install-dismissed';

/** Chrome's `beforeinstallprompt` event (not in the DOM typings). */
interface BeforeInstallPromptEvent extends Event {
  prompt(): Promise<void>;
  userChoice: Promise<{ outcome: 'accepted' | 'dismissed'; platform: string }>;
}

/** What the offer needs from the window; injectable for tests. */
export interface InstallOfferHost {
  matchMedia(query: string): { matches: boolean };
  navigator: { userAgent: string; maxTouchPoints: number; standalone?: boolean };
  localStorage: { getItem(key: string): string | null; setItem(key: string, value: string): void };
  addEventListener(type: string, listener: (event: Event) => void): void;
  removeEventListener(type: string, listener: (event: Event) => void): void;
  agentHarborConfig?: { isElectron?: boolean };
}

export interface InstallOffer {
  /** The current offer (a Solid accessor). */
  current: Accessor<InstallOfferKind>;
  /**
   * Show Chrome's prompt. Resolves with the user's answer, or `unavailable`
   * when there is no prompt to show. Chrome's event can be used once.
   */
  install(): Promise<'accepted' | 'dismissed' | 'unavailable'>;
  /** "Not now": hide the offer, and remember that on this browser. */
  dismiss(): void;
  /** Stop listening to the window. */
  dispose(): void;
}

/** Storage can throw (a private window, blocked site data); treat that as unset. */
function readDismissed(host: InstallOfferHost): boolean {
  try {
    return host.localStorage.getItem(INSTALL_DISMISSED_KEY) !== null;
  } catch {
    return false;
  }
}

/** Track the install offer for a window (the current one by default). */
export function createInstallOffer(
  host: InstallOfferHost = globalThis as unknown as InstallOfferHost,
): InstallOffer {
  const [deferred, setDeferred] = createSignal<BeforeInstallPromptEvent | null>(null);
  const [installed, setInstalled] = createSignal(false);
  const [dismissed, setDismissed] = createSignal(readDismissed(host));

  // Fixed for the page's life: the device, the display mode the page was
  // opened in, and whether this is the desktop app.
  const touchPhone = host.matchMedia('(pointer: coarse)').matches;
  const standalone =
    host.matchMedia('(display-mode: standalone)').matches || host.navigator.standalone === true;
  const electron = !!host.agentHarborConfig?.isElectron;
  const ios = isIosDevice(host.navigator.userAgent, host.navigator.maxTouchPoints);

  const onBeforeInstallPrompt = (event: Event) => {
    // Keep the event for the banner's button instead of Chrome's own bar.
    event.preventDefault();
    setDeferred(event as BeforeInstallPromptEvent);
  };
  const onInstalled = () => {
    setInstalled(true);
    setDeferred(null);
  };
  host.addEventListener('beforeinstallprompt', onBeforeInstallPrompt);
  host.addEventListener('appinstalled', onInstalled);

  const current = () =>
    installOffer({
      touchPhone,
      standalone: standalone || installed(),
      electron,
      ios,
      promptAvailable: deferred() !== null,
      dismissed: dismissed(),
    });

  return {
    current,
    async install() {
      const event = deferred();
      if (!event) return 'unavailable';
      // The event's prompt can be shown only once, whatever the answer.
      setDeferred(null);
      await event.prompt();
      const { outcome } = await event.userChoice;
      return outcome;
    },
    dismiss() {
      setDismissed(true);
      try {
        host.localStorage.setItem(INSTALL_DISMISSED_KEY, new Date().toISOString());
      } catch {
        // Not remembered (storage is blocked); hidden for this page only.
      }
    },
    dispose() {
      host.removeEventListener('beforeinstallprompt', onBeforeInstallPrompt);
      host.removeEventListener('appinstalled', onInstalled);
    },
  };
}

let appOffer: InstallOffer | undefined;

/**
 * The app's one install offer, created on first use. The CSR entry calls this
 * at boot so that an early `beforeinstallprompt` is not missed.
 */
export function appInstallOffer(): InstallOffer {
  appOffer ??= createInstallOffer();
  return appOffer;
}
