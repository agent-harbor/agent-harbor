/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The `windowControls` Storybook global: previews a page as the Electron app
 * draws it on each OS, with the OS window controls over the WebUI's top bar
 * (WUI-SH-9; specs/Design-System/WebUI/top-bar.md TOP-57..TOP-59).
 *
 * Each variant feeds a simulated Window Controls Overlay
 * (src/stories/window-controls-simulation.tsx) to the production watcher
 * (`watchWindowControls`, src/lib/window-controls.ts), which marks the root
 * element and sets the safe-area variables exactly as the app does from the
 * real overlay, and draws stand-ins of the controls where the OS draws them:
 *   macos        the traffic lights at the top-left
 *   windows      minimize / maximize / close at the top-right
 *   linux-right  Electron's Linux buttons at the top-right
 *   linux-left   the same buttons at the top-left
 *
 * Both only on full-page stories: `layout: 'fullscreen'` and a title under one
 * of WINDOW_LEVEL_ROOTS (pages and the shell). A component story is not at
 * the window's corner, even when it fills the frame (a sidebar, a panel).
 */

import type { JSX } from 'solid-js';

import { watchWindowControls } from '../src/lib/window-controls';
import {
  createSimulatedOverlay,
  isWindowControlsVariant,
  SimulatedWindowControls,
  type WindowControlsVariant,
} from '../src/stories/window-controls-simulation';

export type WindowControlsGlobal = 'none' | WindowControlsVariant;

export const WINDOW_CONTROLS_GLOBAL_TYPE = {
  name: 'Window controls',
  description:
    'The OS window controls drawn over the WebUI in the desktop app (full-page stories only)',
  defaultValue: 'none',
  toolbar: {
    title: 'Window controls',
    icon: 'browser',
    dynamicTitle: true,
    items: [
      { value: 'none', title: 'None (browser, native frame, full screen)' },
      { value: 'macos', title: 'macOS traffic lights (left)' },
      { value: 'windows', title: 'Windows buttons (right)' },
      { value: 'linux-right', title: 'Linux buttons (right)' },
      { value: 'linux-left', title: 'Linux buttons (left)' },
    ],
  },
} as const;

/** The Storybook title roots whose stories render a whole window. */
const WINDOW_LEVEL_ROOTS = ['Pages', 'Platform', 'Shell', 'Admin', 'Sign In', 'Prototypes'];

/** True for a story that renders a whole window (a page or the shell). */
export function isWindowLevelStory(context: { title?: string; parameters?: any }): boolean {
  const root = (context.title ?? '').split('/')[0];
  return context.parameters?.layout === 'fullscreen' && WINDOW_LEVEL_ROOTS.includes(root);
}

/** The running simulation (one per preview frame), stopped when the story or the global changes. */
let stopSimulation: (() => void) | null = null;

function simulate(variant: WindowControlsVariant | null): void {
  stopSimulation?.();
  stopSimulation = null;
  if (!variant) return;
  const overlay = createSimulatedOverlay(variant, () => window.innerWidth);
  const stopWatching = watchWindowControls({ overlay, windowWidth: () => window.innerWidth });
  const onResize = () => overlay.notify();
  window.addEventListener('resize', onResize);
  stopSimulation = () => {
    window.removeEventListener('resize', onResize);
    stopWatching();
  };
}

/** The decorator: the production safe area and the stand-in controls on full-page stories. */
export const withWindowControls = (Story: () => JSX.Element, context: any) => {
  const global = context.globals.windowControls;
  const variant = isWindowControlsVariant(global) && isWindowLevelStory(context) ? global : null;
  simulate(variant);
  return (
    <>
      <Story />
      {variant ? <SimulatedWindowControls variant={variant} /> : null}
    </>
  );
};
