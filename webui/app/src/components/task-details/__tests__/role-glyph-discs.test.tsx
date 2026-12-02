/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The role glyph fits its disc at the compact sizes (TDP-AREQ26; WUI-HF-2):
 * `MG` and `</>` at 11 px semibold are wider than a 16 or 20 px circle, so
 * the `2xs` and `xs` discs are capsules that widen with their glyph.
 *
 * jsdom lays out no text (every `scrollWidth` and `clientWidth` is 0), so
 * "the glyph's scrollWidth fits the disc's clientWidth" cannot be measured
 * here. The test checks the style contract that makes it hold in a browser
 * instead: a `min-width` of the box size and no fixed `width`, 3 px side
 * padding, `white-space: nowrap`, the full height, and the 11 px type floor.
 * The AgentAvatar stories (`Components/TaskDetails/AgentAvatar`) show it laid out.
 */

import { cleanup, render, screen } from '@solidjs/testing-library';
import { For } from 'solid-js';
import { afterEach, describe, expect, it } from 'vitest';

import {
  AgentAvatar,
  CAPSULE_PADDING_PX,
  RoleDisc,
  type AvatarSize,
} from '@agent-harbor/webui-shared/components/task-details/AgentAvatar';
import { ROLE_GLYPH } from '@agent-harbor/webui-shared/components/task-details/agent-roles';
import type { SessionRole } from '@agent-harbor/webui-shared/viewmodel/session-breadcrumbs-vm';

afterEach(cleanup);

const ROLES = Object.keys(ROLE_GLYPH) as SessionRole[];
const BOX: Record<'2xs' | 'xs', number> = { '2xs': 16, xs: 20 };

/** The style contract of a capsule disc of `size` showing `role`'s glyph. */
function expectCapsule(disc: HTMLElement, role: SessionRole, size: '2xs' | 'xs') {
  expect(disc.textContent).toBe(ROLE_GLYPH[role]);
  expect(disc.style.minWidth).toBe(`${BOX[size]}px`);
  // No fixed width: a wider glyph widens the disc.
  expect(disc.style.width).toBe('');
  expect(disc.style.height).toBe(`${BOX[size]}px`);
  expect(disc.style.padding).toBe(`0px ${CAPSULE_PADDING_PX}px`);
  expect(disc.style.whiteSpace).toBe('nowrap');
  expect(disc.style.fontSize).toBe('11px');
  // Fully rounded ends.
  expect(disc.className).toContain('rounded-full');
}

describe('the role glyph discs (capsules at 2xs and xs)', () => {
  for (const size of ['2xs', 'xs'] as const) {
    it(`RoleDisc at ${size}: every role's glyph widens its disc, never clipped or shrunk`, () => {
      render(() => <For each={ROLES}>{role => <RoleDisc role={role} size={size} />}</For>);
      const discs = screen.getAllByTestId('role-disc');
      expect(discs).toHaveLength(ROLES.length);
      discs.forEach((disc, index) => expectCapsule(disc, ROLES[index]!, size));
    });
  }

  it("the pill's AgentAvatar at xs: the same capsule, the role's glyph", () => {
    render(() => (
      <For each={ROLES}>
        {role => (
          <AgentAvatar agent={{ id: role, role, label: role, status: 'running' }} size="xs" />
        )}
      </For>
    ));
    for (const role of ROLES) {
      const avatar = screen.getByTestId(`agent-avatar-${role}`);
      const glyph = avatar.querySelector('[aria-hidden="true"]')!;
      expect(glyph.textContent).toBe(ROLE_GLYPH[role]);
      expect(avatar.style.minWidth).toBe('20px');
      expect(avatar.style.width).toBe('');
      expect(avatar.style.padding).toBe(`0px ${CAPSULE_PADDING_PX}px`);
      expect(avatar.style.whiteSpace).toBe('nowrap');
    }
  });

  it('the larger sizes keep their circle (their box holds every glyph)', () => {
    const sizes: AvatarSize[] = ['sm', 'md', 'lg'];
    render(() => <For each={sizes}>{size => <RoleDisc role="implementation" size={size} />}</For>);
    const discs = screen.getAllByTestId('role-disc');
    expect(discs.map(disc => disc.style.width)).toEqual(['24px', '28px', '36px']);
    expect(discs.every(disc => disc.style.minWidth === '')).toBe(true);
  });
});
