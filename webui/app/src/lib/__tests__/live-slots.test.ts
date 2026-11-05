/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The dashboard cards' live-event slots (`specs/WebUI-PRD.md`, "Sessions
 * beside tasks"): at most a few cards hold an event stream at once, the rest
 * wait in order, and a slot passes on when its card goes away.
 */

import { describe, expect, it } from 'vitest';

import { createLiveSlots } from '../live-slots';

describe('live slots', () => {
  it('grants up to the limit, queues the rest in order, and passes a freed slot on', () => {
    const slots = createLiveSlots(2);
    const granted: string[] = [];
    const a = slots.request(() => granted.push('a'));
    const b = slots.request(() => granted.push('b'));
    const c = slots.request(() => granted.push('c'));
    const d = slots.request(() => granted.push('d'));
    expect(granted).toEqual(['a', 'b']);
    expect(slots.held()).toBe(2);

    // A waiting card that goes away gives up its place.
    c();
    a();
    expect(granted).toEqual(['a', 'b', 'd']);
    expect(slots.held()).toBe(2);

    b();
    d();
    expect(slots.held()).toBe(0);
    // Releasing twice frees nothing more.
    d();
    expect(slots.held()).toBe(0);
  });
});
