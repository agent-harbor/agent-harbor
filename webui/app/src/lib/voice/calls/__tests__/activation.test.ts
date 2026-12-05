/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The call's activation mode (lib/voice/calls/activation.ts; WebUI-PRD.md
 * WCALL-AREQ4, Voice-Activation.md § Activation Modes): open microphone,
 * click-to-talk and hold-to-talk, chosen by the user and remembered.
 *
 * Mocks: the media is a fake whose mute and unmute the test reads, because
 * the unit under test is which frames are allowed up, not the audio (that is
 * media.test.ts's); the storage is an in-memory `Storage`.
 */

import { createRoot } from 'solid-js';
import { describe, expect, it } from 'vitest';

import { ACTIVATION_KEY, createCallActivation, type CallActivationMode } from '../activation';

function fakeMedia() {
  const calls: string[] = [];
  return {
    calls,
    media: { mute: () => calls.push('mute'), unmute: () => calls.push('unmute') },
    muted: () => calls.at(-1) === 'mute',
  };
}

function storage(initial: Record<string, string> = {}): Storage {
  const values = new Map(Object.entries(initial));
  return {
    get length() {
      return values.size;
    },
    clear: () => values.clear(),
    getItem: key => values.get(key) ?? null,
    key: index => [...values.keys()][index] ?? null,
    removeItem: key => void values.delete(key),
    setItem: (key, value) => void values.set(key, value),
  };
}

function make(options: { stored?: string; storage?: Storage } = {}) {
  const fake = fakeMedia();
  const store =
    options.storage ?? storage(options.stored ? { [ACTIVATION_KEY]: options.stored } : {});
  const control = createRoot(() => createCallActivation(fake.media, store));
  return { fake, store, control };
}

describe('the call activation mode', () => {
  it('is an open microphone by default', () => {
    const { fake, control } = make();
    expect(control.mode()).toBe('open');
    expect(control.talking()).toBe(true);
    expect(fake.muted()).toBe(false);
  });

  it('click-to-talk: each press starts and ends the speech', () => {
    const { fake, control } = make();
    control.setMode('click');
    expect(control.talking()).toBe(false);
    expect(fake.muted()).toBe(true);
    control.press();
    expect(control.talking()).toBe(true);
    expect(fake.muted()).toBe(false);
    control.press();
    expect(fake.muted()).toBe(true);
  });

  it('hold-to-talk: speech only while held', () => {
    const { fake, control } = make();
    control.setMode('hold');
    expect(fake.muted()).toBe(true);
    control.holdStart();
    expect(control.talking()).toBe(true);
    expect(fake.muted()).toBe(false);
    control.holdEnd();
    expect(control.talking()).toBe(false);
    expect(fake.muted()).toBe(true);
    // A press is not a hold.
    control.press();
    expect(fake.muted()).toBe(true);
  });

  it('back to an open microphone unmutes', () => {
    const { fake, control } = make();
    control.setMode('hold');
    control.setMode('open');
    expect(fake.muted()).toBe(false);
  });

  it('is remembered, and an unknown stored value is ignored', () => {
    const store = storage();
    const first = make({ storage: store });
    first.control.setMode('click');
    expect(store.getItem(ACTIVATION_KEY)).toBe('click');
    const second = make({ storage: store });
    expect(second.control.mode()).toBe('click');
    expect(second.fake.muted()).toBe(true);
    expect(make({ stored: 'shout' }).control.mode()).toBe('open');
  });

  it('works when storage refuses (a private window)', () => {
    const refusing = storage();
    refusing.getItem = () => {
      throw new Error('denied');
    };
    refusing.setItem = () => {
      throw new Error('denied');
    };
    const { control } = make({ storage: refusing });
    expect(control.mode()).toBe('open');
    expect(() => control.setMode('hold' as CallActivationMode)).not.toThrow();
    expect(control.mode()).toBe('hold');
  });

  it("toggle (the compact call bar's microphone button) mutes and unmutes in every mode", () => {
    for (const mode of ['open', 'click', 'hold'] as const) {
      const { fake, control } = make();
      control.setMode(mode);
      const before = control.talking();
      control.toggle();
      expect(control.talking()).toBe(!before);
      expect(fake.muted()).toBe(before);
      control.toggle();
      expect(control.talking()).toBe(before);
      expect(fake.muted()).toBe(!before);
      // The mode is the user's choice; the toggle doesn't change it.
      expect(control.mode()).toBe(mode);
    }
  });
});
