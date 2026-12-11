/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The right sidebar's place, lent to something that takes it over (the call
 * panel, specs/WebUI-PRD.md WCALL-AREQ4): a shown sidebar offers its place,
 * the latest one offered is the one held, the sidebar's own contents stay
 * mounted while it is held, and a withdrawn place hands over to the previous
 * one. No mocks: the real slot in the DOM.
 */

import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, render, screen } from '@solidjs/testing-library';
import { createSignal, Show } from 'solid-js';

import {
  createRightSidebarTakeover,
  RightSidebarHostContext,
  RightSidebarSlot,
} from '@agent-harbor/webui-shared/components/task-details/RightSidebarSlot';

afterEach(cleanup);

const own = (id: string) => screen.getByTestId(id).parentElement as HTMLElement;
const held = (id: string) => own(id).nextElementSibling as HTMLElement;

function mount() {
  const [wanted, setWanted] = createSignal(false);
  const [second, setSecond] = createSignal(true);
  const takeover = createRightSidebarTakeover(wanted);
  render(() => (
    <RightSidebarHostContext.Provider value={takeover.host}>
      <RightSidebarSlot>
        <p data-testid="first">first</p>
      </RightSidebarSlot>
      <Show when={second()}>
        <RightSidebarSlot>
          <p data-testid="second">second</p>
        </RightSidebarSlot>
      </Show>
    </RightSidebarHostContext.Provider>
  ));
  return { takeover, setWanted, setSecond };
}

describe('RightSidebarSlot (WCALL-AREQ4)', () => {
  it('shows its own contents while nothing wants the place', () => {
    const { takeover } = mount();
    expect(takeover.place()).toBeUndefined();
    expect(own('first').style.display).toBe('contents');
    expect(own('second').style.display).toBe('contents');
  });

  it('lends the latest offered place, keeping the contents mounted but hidden', () => {
    const { takeover, setWanted } = mount();
    setWanted(true);
    expect(takeover.place()).toBe(held('second'));
    expect(held('second').style.display).toBe('flex');
    expect(own('second').style.display).toBe('none');
    expect(screen.getByTestId('second')).toBeTruthy();
    // The other sidebar keeps its contents.
    expect(own('first').style.display).toBe('contents');
    setWanted(false);
    expect(takeover.place()).toBeUndefined();
    expect(own('second').style.display).toBe('contents');
  });

  it('hands over to the previous place when the held one is withdrawn', () => {
    const { takeover, setWanted, setSecond } = mount();
    setWanted(true);
    setSecond(false);
    expect(takeover.place()).toBe(held('first'));
    expect(own('first').style.display).toBe('none');
  });

  it('renders its contents alone outside a host', () => {
    render(() => (
      <RightSidebarSlot>
        <p data-testid="alone">alone</p>
      </RightSidebarSlot>
    ));
    expect(screen.getByTestId('alone').parentElement?.getAttribute('data-testid')).not.toBe(
      'right-sidebar-own',
    );
  });
});
