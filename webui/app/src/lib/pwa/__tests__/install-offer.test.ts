/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the install offer (specs/Phone-PWA.md § Installing).
 *
 * Mock justification: the window is a hand-written double of the members the
 * offer reads (matchMedia, navigator, localStorage, event listeners). jsdom has
 * neither `beforeinstallprompt` nor display modes; whether real phone browsers
 * show the banner is what the phone-pwa Playwright suite tests against a hub.
 */

import { describe, expect, it, vi } from 'vitest';

import {
  INSTALL_DISMISSED_KEY,
  createInstallOffer,
  installOffer,
  isIosDevice,
  type InstallOfferHost,
} from '../install-offer';

const IPHONE_UA =
  'Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1';
const IPAD_DESKTOP_UA =
  'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15';
const PIXEL_UA =
  'Mozilla/5.0 (Linux; Android 14; Pixel 7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Mobile Safari/537.36';

const phone = {
  touchPhone: true,
  standalone: false,
  electron: false,
  ios: false,
  promptAvailable: false,
  dismissed: false,
};

describe('installOffer', () => {
  it('offers Chrome’s prompt once the browser made it available', () => {
    expect(installOffer({ ...phone, promptAvailable: true })).toBe('prompt');
  });

  it('offers nothing on Android before the browser says the app is installable', () => {
    expect(installOffer(phone)).toBe('none');
  });

  it('shows the guide on iOS, which has no prompt', () => {
    expect(installOffer({ ...phone, ios: true })).toBe('ios-guide');
  });

  it('offers nothing inside the installed app, the desktop app, off a phone, or once dismissed', () => {
    const ready = { ...phone, promptAvailable: true, ios: true };
    expect(installOffer({ ...ready, standalone: true })).toBe('none');
    expect(installOffer({ ...ready, electron: true })).toBe('none');
    expect(installOffer({ ...ready, touchPhone: false })).toBe('none');
    expect(installOffer({ ...ready, dismissed: true })).toBe('none');
  });
});

describe('isIosDevice', () => {
  it('recognises an iPhone and an iPad that reports a Mac', () => {
    expect(isIosDevice(IPHONE_UA, 5)).toBe(true);
    expect(isIosDevice(IPAD_DESKTOP_UA, 5)).toBe(true);
  });

  it('does not take a Mac or an Android phone for iOS', () => {
    expect(isIosDevice(IPAD_DESKTOP_UA, 0)).toBe(false);
    expect(isIosDevice(PIXEL_UA, 5)).toBe(false);
  });
});

/** A window double: media queries by string, event listeners, storage. */
function host(opts: { ua?: string; standalone?: boolean; coarse?: boolean; stored?: string }) {
  const listeners = new Map<string, Set<(event: Event) => void>>();
  const storage = new Map<string, string>(
    opts.stored ? [[INSTALL_DISMISSED_KEY, opts.stored]] : [],
  );
  const value: InstallOfferHost = {
    matchMedia: (query: string) => ({
      matches:
        (query === '(display-mode: standalone)' && !!opts.standalone) ||
        (query === '(pointer: coarse)' && opts.coarse !== false),
    }),
    navigator: { userAgent: opts.ua ?? PIXEL_UA, maxTouchPoints: 5 },
    localStorage: {
      getItem: key => storage.get(key) ?? null,
      setItem: (key, item) => void storage.set(key, item),
    },
    addEventListener: (type, listener) => {
      if (!listeners.has(type)) listeners.set(type, new Set());
      listeners.get(type)!.add(listener);
    },
    removeEventListener: (type, listener) => void listeners.get(type)?.delete(listener),
  };
  const fire = (type: string, event: Event) => listeners.get(type)?.forEach(l => l(event));
  return { value, fire, storage };
}

/** A `beforeinstallprompt` double whose prompt answers with the given outcome. */
function promptEvent(outcome: 'accepted' | 'dismissed') {
  return Object.assign(new Event('beforeinstallprompt'), {
    prompt: vi.fn(async () => undefined),
    userChoice: Promise.resolve({ outcome, platform: 'web' }),
  });
}

describe('createInstallOffer', () => {
  it('keeps Chrome’s event, keeps the browser’s own bar away, and offers the prompt', () => {
    const h = host({});
    const offer = createInstallOffer(h.value);
    expect(offer.current()).toBe('none');
    const event = promptEvent('accepted');
    const preventDefault = vi.spyOn(event, 'preventDefault');
    h.fire('beforeinstallprompt', event);
    expect(preventDefault).toHaveBeenCalled();
    expect(offer.current()).toBe('prompt');
    offer.dispose();
  });

  it('shows Chrome’s prompt on install, and offers nothing after it is answered', async () => {
    const h = host({});
    const offer = createInstallOffer(h.value);
    const event = promptEvent('dismissed');
    h.fire('beforeinstallprompt', event);
    await expect(offer.install()).resolves.toBe('dismissed');
    expect(event.prompt).toHaveBeenCalledOnce();
    // Chrome's event can be used once; a second install has nothing to show.
    expect(offer.current()).toBe('none');
    await expect(offer.install()).resolves.toBe('unavailable');
  });

  it('offers nothing once the app is installed', () => {
    const h = host({});
    const offer = createInstallOffer(h.value);
    h.fire('beforeinstallprompt', promptEvent('accepted'));
    h.fire('appinstalled', new Event('appinstalled'));
    expect(offer.current()).toBe('none');
  });

  it('shows the guide on an iPhone, and Not now hides it for good on this browser', () => {
    const h = host({ ua: IPHONE_UA });
    const offer = createInstallOffer(h.value);
    expect(offer.current()).toBe('ios-guide');
    offer.dismiss();
    expect(offer.current()).toBe('none');
    expect(h.storage.get(INSTALL_DISMISSED_KEY)).toBeTruthy();
    expect(createInstallOffer(host({ ua: IPHONE_UA, stored: '1' }).value).current()).toBe('none');
  });

  it('offers nothing in the installed app or off a touch screen', () => {
    expect(createInstallOffer(host({ ua: IPHONE_UA, standalone: true }).value).current()).toBe(
      'none',
    );
    expect(createInstallOffer(host({ ua: IPHONE_UA, coarse: false }).value).current()).toBe('none');
  });

  it('still offers the install when storage throws (a private window)', () => {
    const h = host({ ua: IPHONE_UA });
    h.value.localStorage = {
      getItem: () => {
        throw new Error('blocked');
      },
      setItem: () => {
        throw new Error('blocked');
      },
    };
    const offer = createInstallOffer(h.value);
    expect(offer.current()).toBe('ios-guide');
    offer.dismiss(); // hides for this page even though it cannot remember
    expect(offer.current()).toBe('none');
  });
});
