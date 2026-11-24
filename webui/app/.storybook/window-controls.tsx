/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The `windowControls` Storybook global: previews a page as the Electron app
 * on macOS draws it, with the OS window controls (the traffic lights) over the
 * WebUI's top-left corner (WUI-SH-9; specs/Design-System/WebUI/top-bar.md
 * TOP-57..TOP-59).
 *
 * `macos` sets the production attribute `data-window-controls="macos-inset"`
 * on the root element, so the production safe-area CSS applies (app.css), and
 * draws a stand-in of the lights where `trafficLightPosition`
 * (electron-app/src/main/index.ts, { x: 16, y: 25 }) puts them: three 12 px
 * circles with a 1 px darker rim, 8 px apart, centred at x = 23, 43, 63 and
 * y = 32. The stand-in ignores the pointer and paints above everything.
 *
 * Both only on full-page stories: `layout: 'fullscreen'` and a title under one
 * of WINDOW_LEVEL_ROOTS (pages and the shell). A component story is not at
 * the window's corner, even when it fills the frame (a sidebar, a panel). There is no Windows or Linux option: those
 * apps keep the native window frame, so nothing is drawn over the WebUI there.
 */

import { For, type JSX } from 'solid-js';

import { setWindowControlsMode } from '../src/lib/window-controls';

export type WindowControlsGlobal = 'none' | 'macos';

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
      { value: 'none', title: 'None (browser, Windows/Linux frame)' },
      { value: 'macos', title: 'macOS traffic lights' },
    ],
  },
} as const;

/** The macOS lights: fill and the 1 px darker rim. */
const LIGHTS = [
  { name: 'close', fill: '#ff5f57', rim: '#e0443e' },
  { name: 'minimize', fill: '#febc2e', rim: '#dea123' },
  { name: 'zoom', fill: '#28c840', rim: '#1aab29' },
];

/** The first light's top-left corner: trafficLightPosition + 1 px (the 14 px button frame around the 12 px light). */
const FIRST_LIGHT = { left: 17, top: 26 };
const LIGHT_SIZE = 12;
const LIGHT_GAP = 8;

export function TrafficLights(): JSX.Element {
  return (
    <div
      aria-hidden="true"
      data-testid="simulated-window-controls"
      style={{
        position: 'fixed',
        left: `${FIRST_LIGHT.left}px`,
        top: `${FIRST_LIGHT.top}px`,
        display: 'flex',
        gap: `${LIGHT_GAP}px`,
        'z-index': 2147483647,
        'pointer-events': 'none',
      }}
    >
      <For each={LIGHTS}>
        {light => (
          <span
            data-light={light.name}
            style={{
              display: 'block',
              width: `${LIGHT_SIZE}px`,
              height: `${LIGHT_SIZE}px`,
              'box-sizing': 'border-box',
              'border-radius': '50%',
              background: light.fill,
              border: `1px solid ${light.rim}`,
            }}
          />
        )}
      </For>
    </div>
  );
}

/** The Storybook title roots whose stories render a whole window. */
const WINDOW_LEVEL_ROOTS = ['Pages', 'Platform', 'Shell', 'Admin', 'Sign In', 'Prototypes'];

/** True for a story that renders a whole window (a page or the shell). */
export function isWindowLevelStory(context: { title?: string; parameters?: any }): boolean {
  const root = (context.title ?? '').split('/')[0];
  return context.parameters?.layout === 'fullscreen' && WINDOW_LEVEL_ROOTS.includes(root);
}

/** The decorator: the attribute and the stand-in lights on full-page stories. */
export const withWindowControls = (Story: () => JSX.Element, context: any) => {
  const on = context.globals.windowControls === 'macos' && isWindowLevelStory(context);
  setWindowControlsMode(on ? 'macos-inset' : null);
  return (
    <>
      <Story />
      {on ? <TrafficLights /> : null}
    </>
  );
};
