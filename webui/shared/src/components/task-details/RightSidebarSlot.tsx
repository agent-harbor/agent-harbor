/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The right sidebar's place, lent to something that takes it over while it
 * is open: the call panel, which "takes the right sidebar's place on pages
 * that have one (the sidebar's contents return when the panel closes or
 * collapses into the call bar), and is an overlay of the same width on pages
 * that don't" (specs/WebUI-PRD.md WCALL-AREQ4).
 *
 * {@link TaskDetailsShell} wraps its right sidebar's contents in a
 * {@link RightSidebarSlot}, so every page drawn in that shell offers the
 * place while its right sidebar is shown, whether the app shell draws the
 * shell or the page draws its own. The holder (the app shell's call) makes a
 * {@link createRightSidebarTakeover} over whether it wants a place, provides
 * its host, and renders into {@link RightSidebarTakeover.place} when there
 * is one, or as its overlay when there is none. The sidebar's own contents
 * stay mounted while the place is lent (a diff keeps its scroll, a form its
 * text), hidden by `display: none`.
 */

import {
  createContext,
  createSignal,
  onCleanup,
  onMount,
  useContext,
  type Accessor,
  type JSX,
} from 'solid-js';

/** What a {@link RightSidebarSlot} talks to. */
export interface RightSidebarHost {
  /** A shown right sidebar offers its place; returns the withdrawal. */
  offer(place: HTMLElement): () => void;
  /** Whether that place is lent now. */
  holds(place: HTMLElement): boolean;
}

export const RightSidebarHostContext = createContext<RightSidebarHost>();

export interface RightSidebarTakeover {
  /** Provide it (RightSidebarHostContext) around the pages. */
  host: RightSidebarHost;
  /**
   * Where the holder renders while it wants a place: the latest place offered
   * (the innermost, most recently shown sidebar); absent when it doesn't want
   * one or no sidebar is shown.
   */
  place: Accessor<HTMLElement | undefined>;
}

export function createRightSidebarTakeover(wanted: Accessor<boolean>): RightSidebarTakeover {
  const [offers, setOffers] = createSignal<readonly HTMLElement[]>([]);
  const place = () => (wanted() ? offers().at(-1) : undefined);
  return {
    host: {
      offer(el) {
        setOffers(list => [...list, el]);
        return () => setOffers(list => list.filter(other => other !== el));
      },
      holds: el => place() === el,
    },
    place,
  };
}

/** A right sidebar's contents, which give their place to a holder that wants it. */
export function RightSidebarSlot(props: { children: JSX.Element }): JSX.Element {
  const host = useContext(RightSidebarHostContext);
  if (!host) return <>{props.children}</>;
  const [place, setPlace] = createSignal<HTMLDivElement>();
  onMount(() => {
    const el = place();
    if (el) onCleanup(host.offer(el));
  });
  const lent = () => {
    const el = place();
    return el !== undefined && host.holds(el);
  };
  return (
    <>
      {/* `contents`: the wrapper adds no box, so the sidebar lays its contents out as before. */}
      <div style={{ display: lent() ? 'none' : 'contents' }} data-testid="right-sidebar-own">
        {props.children}
      </div>
      <div
        ref={setPlace}
        class="min-h-0 flex-1 flex-col"
        style={{ display: lent() ? 'flex' : 'none' }}
        data-testid="right-sidebar-place"
      />
    </>
  );
}
