// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The localizer a render uses (specs/Localization.md § WebUI, "Server
 * rendering"). Each server request, and the client's app root, renders under an
 * `L10nProvider` holding its own localizer, so concurrent server renders never
 * share a locale. `useLocalizer` and `format` read the nearest provider and fall
 * back to the process default outside a render (event handlers, tests).
 */

import { type Accessor, createContext, type JSX, useContext } from 'solid-js';

import type { Localizer } from './localizer';

export const L10nContext = createContext<Accessor<Localizer>>();

/** Provides `localizer` to everything rendered inside it. */
export function L10nProvider(props: {
  localizer: Accessor<Localizer>;
  children: JSX.Element;
}): JSX.Element {
  return <L10nContext.Provider value={props.localizer}>{props.children}</L10nContext.Provider>;
}

/** The nearest provider's localizer, or undefined outside a provider or a render. */
export function useProvidedLocalizer(): Localizer | undefined {
  return useContext(L10nContext)?.();
}
