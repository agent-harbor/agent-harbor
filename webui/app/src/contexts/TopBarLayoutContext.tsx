/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The top bar's breadcrumb layout, a design variant the operator compares
 * against the current bar (specs/Design-System/WebUI/top-bar.md, TOP-60..TOP-63;
 * operator, 2026-11-24: "I'd like to see a version where the issue counts and
 * the areqs count are visibile right in the breadcrumps for the selected
 * workspace. We can also move the title before the progress bar circle and the
 * priority setter."):
 *
 *  - `classic`            [workspace ▾] › [pie] [priority] title …  (the default)
 *  - `workspace-counts`   [workspace · issues · AREQs ▾] › title [pie] [priority] …
 *
 * A story chooses one with `TopBarLayoutProvider layout=…`; the app's layout
 * provides the operator's stored choice (`localStorage`
 * `agent-harbor-top-bar-layout`, read after mount so the server render and the
 * hydration agree), `classic` when none.
 */

import { createContext, createSignal, onMount, useContext, type JSX } from 'solid-js';

export type TopBarLayout = 'classic' | 'workspace-counts';

export const TOP_BAR_LAYOUTS: readonly TopBarLayout[] = ['classic', 'workspace-counts'];

export const TOP_BAR_LAYOUT_STORAGE_KEY = 'agent-harbor-top-bar-layout';

export function isTopBarLayout(value: unknown): value is TopBarLayout {
  return value === 'classic' || value === 'workspace-counts';
}

const CLASSIC: () => TopBarLayout = () => 'classic';

const TopBarLayoutContext = createContext<() => TopBarLayout>(CLASSIC);

export interface TopBarLayoutProviderProps {
  /** A fixed layout (a story's); absent: the stored choice, `classic` until it is read. */
  layout?: TopBarLayout;
  children: JSX.Element;
}

export function TopBarLayoutProvider(props: TopBarLayoutProviderProps): JSX.Element {
  const [stored, setStored] = createSignal<TopBarLayout>('classic');
  onMount(() => {
    if (props.layout) return;
    try {
      const value = window.localStorage.getItem(TOP_BAR_LAYOUT_STORAGE_KEY);
      if (isTopBarLayout(value)) setStored(value);
    } catch {
      // No storage (a private window, blocked site data): the default.
    }
  });
  const layout = () => props.layout ?? stored();
  return (
    <TopBarLayoutContext.Provider value={layout}>{props.children}</TopBarLayoutContext.Provider>
  );
}

/** The breadcrumb layout in effect; `classic` outside a provider. */
export function useTopBarLayout(): () => TopBarLayout {
  return useContext(TopBarLayoutContext) ?? CLASSIC;
}
