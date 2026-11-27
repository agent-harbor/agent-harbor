// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ui.motion` and `ui.motionSpeed` (specs/Design-System/Design-System.md,
// "Motion"): the saved choice, the URL's override, what the root shows, the
// head script that applies it before the first paint, and the helper that
// script-driven motion reads.

import { afterEach, describe, expect, it, vi } from 'vitest';

import {
  afterSizeSettles,
  animateHeightChanges,
  MOTION_EASE_OUT,
  MOTION_MS,
  motionDuration,
  motionEnabled,
  motionScale,
  motionSetting,
  onMotionChoice,
  scrollBehavior,
  scrollIntoView,
  setMotionSetting,
  setMotionSpeed,
  startMotion,
} from './motion.js';
import { applyMotion, MOTION_SPEEDS, motionFactor, resolveMotion } from './motion-setting.js';
import {
  motionBootScript,
  readMotionSetting,
  readMotionSpeedSetting,
  saveMotionSetting,
  saveMotionSpeedSetting,
} from './ui-settings.js';

function fakeRoot() {
  const attributes = new Map<string, string>();
  const properties = new Map<string, string>();
  return {
    setAttribute: (name: string, value: string) => void attributes.set(name, value),
    getAttribute: (name: string) => attributes.get(name) ?? null,
    style: {
      setProperty: (name: string, value: string) => void properties.set(name, value),
      getPropertyValue: (name: string) => properties.get(name) ?? '',
    },
  };
}

function stubPage(options: {
  stored?: Record<string, string>;
  search?: string;
  reduced?: boolean;
}) {
  const items = new Map(Object.entries(options.stored ?? {}));
  const listeners = new Set<() => void>();
  const query = {
    matches: options.reduced === true,
    addEventListener: (_: string, fn: () => void) => void listeners.add(fn),
    removeEventListener: (_: string, fn: () => void) => void listeners.delete(fn),
  };
  const root = fakeRoot();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => items.get(key) ?? null,
    setItem: (key: string, value: string) => void items.set(key, value),
  });
  vi.stubGlobal('location', { search: options.search ?? '' });
  vi.stubGlobal('matchMedia', (q: string) =>
    q.includes('reduced-motion') ? query : { matches: false },
  );
  vi.stubGlobal('document', { documentElement: root });
  vi.stubGlobal('window', globalThis);
  const osChanges = (reduced: boolean) => {
    query.matches = reduced;
    for (const fn of listeners) fn();
  };
  return { items, root, osChanges };
}

describe('ui.motion / ui.motionSpeed', () => {
  afterEach(() => vi.unstubAllGlobals());

  it('default to system and normal; system is off when the OS asks for reduced motion', () => {
    stubPage({});
    expect(readMotionSetting()).toBe('system');
    expect(readMotionSpeedSetting()).toBe('normal');
    expect(resolveMotion('system', false)).toBe('on');
    expect(resolveMotion('system', true)).toBe('off');
    expect(resolveMotion('on', true)).toBe('on');
    expect(resolveMotion('off', false)).toBe('off');
  });

  it('read the saved choice and the URL over it; an unknown value is the default', () => {
    const { items } = stubPage({});
    saveMotionSetting('off');
    saveMotionSpeedSetting('fast');
    expect(items.get('ah.ui.motion')).toBe('off');
    expect(items.get('ah.ui.motionSpeed')).toBe('fast');
    expect(readMotionSetting()).toBe('off');
    expect(readMotionSpeedSetting()).toBe('fast');
    vi.stubGlobal('location', { search: '?motion=on&motionSpeed=slow' });
    expect(readMotionSetting()).toBe('on');
    expect(readMotionSpeedSetting()).toBe('slow');
    stubPage({ stored: { 'ah.ui.motion': 'sometimes', 'ah.ui.motionSpeed': 'warp' } });
    expect(readMotionSetting()).toBe('system');
    expect(readMotionSpeedSetting()).toBe('normal');
  });

  it('the speed steps are Slow 1.5, Normal 1 and Fast 0.6', () => {
    expect(MOTION_SPEEDS.map(s => [s.id, s.factor])).toEqual([
      ['slow', 1.5],
      ['normal', 1],
      ['fast', 0.6],
    ]);
  });

  it('marks the root with data-motion and --motion-scale', () => {
    const { root } = stubPage({});
    applyMotion('off', 'slow', root as unknown as HTMLElement);
    expect(root.getAttribute('data-motion')).toBe('off');
    expect(root.style.getPropertyValue('--motion-scale')).toBe('1.5');
  });

  it('the head script applies the same motion as applyMotion', () => {
    const cases: {
      stored?: Record<string, string>;
      search?: string;
      reduced?: boolean;
      motion: string;
      scale: string;
    }[] = [
      { motion: 'on', scale: '1' },
      { reduced: true, motion: 'off', scale: '1' },
      { stored: { 'ah.ui.motion': 'on' }, reduced: true, motion: 'on', scale: '1' },
      {
        stored: { 'ah.ui.motion': 'off', 'ah.ui.motionSpeed': 'fast' },
        motion: 'off',
        scale: '0.6',
      },
      { stored: { 'ah.ui.motionSpeed': 'slow' }, motion: 'on', scale: '1.5' },
      { stored: { 'ah.ui.motion': 'on' }, search: '?motion=off', motion: 'off', scale: '1' },
    ];
    for (const { motion, scale, ...page } of cases) {
      const { root } = stubPage(page);
      new Function(motionBootScript())();
      expect(root.getAttribute('data-motion'), JSON.stringify(page)).toBe(motion);
      expect(root.style.getPropertyValue('--motion-scale'), JSON.stringify(page)).toBe(scale);
      vi.unstubAllGlobals();
    }
  });
});

describe('the motion helper (lib/motion.ts)', () => {
  afterEach(() => {
    setMotionSetting('system');
    setMotionSpeed('normal');
    vi.unstubAllGlobals();
  });

  it('scales script durations by the speed, and scrolls smoothly, while motion is on', () => {
    const { root } = stubPage({});
    setMotionSetting('on');
    for (const speed of MOTION_SPEEDS) {
      setMotionSpeed(speed.id);
      expect(motionEnabled()).toBe(true);
      expect(motionScale()).toBe(motionFactor(speed.id));
      expect(motionDuration(200)).toBeCloseTo(200 * speed.factor);
      expect(root.style.getPropertyValue('--motion-scale')).toBe(String(speed.factor));
    }
    expect(scrollBehavior()).toBe('smooth');
    expect(root.getAttribute('data-motion')).toBe('on');
  });

  it('has no effect while motion is off: every duration is 0 at any speed', () => {
    const { root, items } = stubPage({});
    setMotionSetting('off');
    for (const speed of MOTION_SPEEDS) {
      setMotionSpeed(speed.id);
      expect(motionEnabled()).toBe(false);
      expect(motionScale()).toBe(0);
      expect(motionDuration(200)).toBe(0);
    }
    expect(scrollBehavior()).toBe('auto');
    expect(root.getAttribute('data-motion')).toBe('off');
    expect(items.get('ah.ui.motion')).toBe('off');
  });

  it("scrolls with the motion's behaviour, and skips where there is no scrollIntoView", () => {
    stubPage({});
    const calls: unknown[] = [];
    const element = { scrollIntoView: (options: unknown) => calls.push(options) };
    setMotionSetting('on');
    scrollIntoView(element as unknown as Element, { block: 'center' });
    setMotionSetting('off');
    scrollIntoView(element as unknown as Element, { block: 'start' });
    expect(calls).toEqual([
      { block: 'center', behavior: 'smooth' },
      { block: 'start', behavior: 'auto' },
    ]);
    // jsdom and other layout-less hosts: no method, no element.
    expect(() => scrollIntoView({} as Element)).not.toThrow();
    expect(() => scrollIntoView(null)).not.toThrow();
  });

  it('system follows the OS reduced-motion preference as it changes', () => {
    const { root, osChanges } = stubPage({ reduced: true });
    const stop = startMotion();
    expect(root.getAttribute('data-motion')).toBe('off');
    expect(motionEnabled()).toBe(false);
    osChanges(false);
    expect(root.getAttribute('data-motion')).toBe('on');
    expect(motionEnabled()).toBe(true);
    // An explicit choice overrides the OS.
    setMotionSetting('on');
    osChanges(true);
    expect(motionEnabled()).toBe(true);
    stop();
  });

  it("tells the account sync of the user's choices, not of the account's (THM-8l)", () => {
    const { items, root } = stubPage({});
    const heard: unknown[] = [];
    const stop = onMotionChoice(choice => heard.push(choice));
    setMotionSetting('off');
    setMotionSpeed('slow');
    expect(heard).toEqual([
      { name: 'ui.motion', value: 'off' },
      { name: 'ui.motionSpeed', value: 'slow' },
    ]);
    items.clear();
    setMotionSetting('on', { fromAccount: true });
    expect(motionSetting()).toBe('on');
    expect(root.getAttribute('data-motion')).toBe('on');
    expect(items.has('ah.ui.motion')).toBe(false);
    expect(heard).toHaveLength(2);
    stop();
    setMotionSetting('off');
    expect(heard).toHaveLength(2);
  });
});

/** A box and its content for animateHeightChanges, without a layout engine. */
function fakeBox(holdEdge?: () => void) {
  let observerCallback: ((entries: { target: unknown }[]) => void) | undefined;
  vi.stubGlobal(
    'ResizeObserver',
    class {
      constructor(cb: (entries: { target: unknown }[]) => void) {
        observerCallback = cb;
      }
      observe() {}
      disconnect() {}
    },
  );
  const frames: (() => void)[] = [];
  vi.stubGlobal('requestAnimationFrame', (fn: () => void) => frames.push(fn));
  const animations: {
    keyframes: { height: string }[];
    options: KeyframeAnimationOptions;
    cancelled: boolean;
    onfinish: (() => void) | null;
    cancel(): void;
  }[] = [];
  const box = {
    /** The height layout would give it (its content's). */
    natural: 100,
    /** The height on screen mid-animation. */
    onScreen: 100,
    get running() {
      return animations.some(a => !a.cancelled && a.onfinish);
    },
    getBoundingClientRect() {
      return { height: box.running ? box.onScreen : box.natural };
    },
    animate(keyframes: { height: string }[], options: KeyframeAnimationOptions) {
      const animation = {
        keyframes,
        options,
        cancelled: false,
        onfinish: null as (() => void) | null,
        cancel() {
          animation.cancelled = true;
        },
      };
      animations.push(animation);
      return animation;
    },
  };
  const content = {};
  const clip = { style: { overflowY: 'auto' } };
  const contentChanged = (height: number) => {
    box.natural = height;
    observerCallback!([{ target: content }, { target: box }]);
  };
  const finish = () => {
    const a = animations[animations.length - 1]!;
    box.onScreen = box.natural;
    const done = a.onfinish;
    a.onfinish = null;
    done?.();
  };
  const runFrames = () => {
    while (frames.length) frames.shift()!();
  };
  const stop = animateHeightChanges(
    box as unknown as HTMLElement,
    content as unknown as HTMLElement,
    { clip: clip as unknown as HTMLElement, holdEdge },
  );
  // The observer's first report: where it starts.
  observerCallback!([{ target: content }, { target: box }]);
  return { box, clip, animations, contentChanged, finish, runFrames, stop };
}

describe('animateHeightChanges (Design-System.md "Motion" → Size changes)', () => {
  afterEach(() => {
    setMotionSetting('system');
    setMotionSpeed('normal');
    vi.unstubAllGlobals();
  });

  it('grows from the height shown to the new one, over the base token at ease-out', () => {
    stubPage({});
    setMotionSetting('on');
    const { box, clip, animations, contentChanged, finish, runFrames } = fakeBox();
    expect(animations).toHaveLength(0);
    contentChanged(300);
    expect(animations).toHaveLength(1);
    expect(animations[0]!.keyframes).toEqual([{ height: '100px' }, { height: '300px' }]);
    expect(animations[0]!.options).toEqual({
      duration: MOTION_MS.base,
      easing: MOTION_EASE_OUT,
    });
    // No scrollbar comes and goes while it grows.
    expect(clip.style.overflowY).toBe('hidden');
    const settled = vi.fn();
    afterSizeSettles(box as unknown as Element, settled);
    runFrames();
    expect(settled).not.toHaveBeenCalled();
    finish();
    expect(settled).toHaveBeenCalledOnce();
    expect(clip.style.overflowY).toBe('auto');
  });

  it('follows the speed', () => {
    stubPage({});
    setMotionSetting('on');
    setMotionSpeed('slow');
    const { animations, contentChanged } = fakeBox();
    contentChanged(300);
    expect(animations[0]!.options.duration).toBeCloseTo(MOTION_MS.base * 1.5);
  });

  it('reverses mid-way from the height on screen, without a jump', () => {
    stubPage({});
    setMotionSetting('on');
    // The pinned edge is re-pinned where it shows, mid-way and once settled.
    const holdEdge = vi.fn();
    const { box, clip, animations, contentChanged, finish } = fakeBox(holdEdge);
    contentChanged(300);
    expect(holdEdge).not.toHaveBeenCalled();
    box.onScreen = 180;
    contentChanged(100);
    expect(holdEdge).toHaveBeenCalledOnce();
    expect(animations[0]!.cancelled).toBe(true);
    expect(animations[1]!.keyframes).toEqual([{ height: '180px' }, { height: '100px' }]);
    expect(clip.style.overflowY).toBe('auto');
    finish();
    expect(holdEdge).toHaveBeenCalledTimes(2);
  });

  it('is instant while motion is off, and what waits for it runs after the change is laid out', () => {
    stubPage({});
    setMotionSetting('off');
    const { box, animations, contentChanged, runFrames } = fakeBox();
    contentChanged(300);
    contentChanged(120);
    expect(animations).toHaveLength(0);
    const settled = vi.fn();
    afterSizeSettles(box as unknown as Element, settled);
    expect(settled).not.toHaveBeenCalled();
    runFrames();
    expect(settled).toHaveBeenCalledOnce();
  });

  it('stopping it cancels the animation and releases what waits', () => {
    stubPage({});
    setMotionSetting('on');
    const { box, clip, animations, contentChanged, runFrames, stop } = fakeBox();
    contentChanged(300);
    const settled = vi.fn();
    afterSizeSettles(box as unknown as Element, settled);
    runFrames();
    stop();
    expect(animations[0]!.cancelled).toBe(true);
    expect(clip.style.overflowY).toBe('auto');
    expect(settled).toHaveBeenCalledOnce();
  });
});
