/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A page's side panel in the shell's right sidebar (WUI-SH-11): the content
 * area for what is clicked in the centre column (the operator, 2026-11-24:
 * "Where appropriate they can also have a right sidebar as a content area for
 * loading stuff clicked in the central column"). A page renders
 * `<ShellSidePanel>` where its detail view is; inside {@link AppShellView}
 * the content moves into the right sidebar and the right toggle is enabled
 * (TOP-66); outside a shell (a unit test of the page) it renders in place.
 */

import {
  createContext,
  createEffect,
  getOwner,
  on,
  onCleanup,
  runWithOwner,
  useContext,
  type JSX,
} from 'solid-js';

/** A page's registered side panel. */
export interface ShellSidePanelRegistration {
  /** What the panel holds, for the toggle's label ("Toggle the inspector"). */
  label: string;
  /** The panel's content, built under the page's owner (its contexts). */
  content: () => JSX.Element;
}

export interface ShellSidePanelHost {
  /** Registers the page's panel; returns its removal. */
  register: (panel: ShellSidePanelRegistration) => () => void;
  /** Shows the right sidebar for this page (not saved as the user's choice). */
  reveal: () => void;
}

export const ShellSidePanelContext = createContext<ShellSidePanelHost>();

export interface ShellSidePanelProps {
  label: string;
  /**
   * When this value changes to a truthy one (a new selection), the right
   * sidebar is shown if it was hidden.
   */
  revealOn?: unknown;
  children: JSX.Element;
}

export function ShellSidePanel(props: ShellSidePanelProps): JSX.Element {
  const host = useContext(ShellSidePanelContext);
  if (!host) return <>{props.children}</>;
  const owner = getOwner();
  const unregister = host.register({
    get label() {
      return props.label;
    },
    content: () => runWithOwner(owner, () => props.children),
  });
  onCleanup(unregister);
  createEffect(
    on(
      () => props.revealOn,
      value => {
        if (value) host.reveal();
      },
      { defer: true },
    ),
  );
  return null;
}
