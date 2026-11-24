/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A simulated Window Controls Overlay for Storybook (WUI-SH-9; top-bar.md
 * TOP-57..TOP-59). A story frame is a browser page, so it has no overlay of
 * its own: this module stands in for `navigator.windowControlsOverlay` with
 * the geometry each desktop OS reports in the Electron app, and draws
 * stand-ins of the controls where the OS (or Electron) draws them. The
 * production code (src/lib/window-controls.ts) consumes the simulated overlay
 * exactly as it consumes the real one, so a story checks the production
 * safe area, not a copy of it.
 *
 * The geometry, per variant (CSS px; W is the window's width):
 *   macos        the traffic lights at `trafficLightPosition` { x: 16, y: 25 }
 *                (electron-app/src/main/window-controls.ts): three 12 px
 *                lights in 14 px frames 6 px apart, x = 16..70, centred on
 *                y = 32. Electron reports the lights' container with the
 *                position as its margins on every side: the free area is
 *                { x: 86, y: 0, width: W - 86, height: 64 }.
 *   windows      minimize / maximize / close at the top-right, each ~46 px
 *                wide and as tall as the overlay (54 px, the top bar's
 *                height): { x: 0, y: 0, width: W - 138, height: 54 }.
 *   linux-right  Electron 41 draws its own three 32 px buttons at the
 *                top-right: { x: 0, y: 0, width: W - 96, height: 54 }.
 *   linux-left   the same buttons at the top-left, as a desktop whose button
 *                layout puts them there would want them (Electron 41 itself
 *                always puts them at the right: Agent-Harbor-GUI.md § Window
 *                Management); it checks the WebUI takes leading controls
 *                from the overlay too: { x: 96, y: 0, width: W - 96, height: 54 }.
 */

import { For, Show, type JSX } from 'solid-js';

import type { TitlebarAreaRect, WindowControlsOverlayLike } from '../lib/window-controls';

export const WINDOW_CONTROLS_VARIANTS = ['macos', 'windows', 'linux-right', 'linux-left'] as const;
export type WindowControlsVariant = (typeof WINDOW_CONTROLS_VARIANTS)[number];

export function isWindowControlsVariant(value: unknown): value is WindowControlsVariant {
  return (WINDOW_CONTROLS_VARIANTS as readonly unknown[]).includes(value);
}

/** The overlay height the app sets on Windows and Linux: the top bar's height. */
export const OVERLAY_HEIGHT = 54;
/** The macOS lights' container: trafficLightPosition margins around the 54 x 14 px cluster. */
const MACOS_CONTAINER = { width: 86, height: 64 };
const WINDOWS_BUTTON_WIDTH = 46;
const LINUX_BUTTON_WIDTH = 32;

/** The free titlebar area the variant's overlay reports in a window `width` px wide. */
export function simulatedTitlebarAreaRect(
  variant: WindowControlsVariant,
  width: number,
): TitlebarAreaRect {
  switch (variant) {
    case 'macos':
      return {
        x: MACOS_CONTAINER.width,
        y: 0,
        width: width - MACOS_CONTAINER.width,
        height: MACOS_CONTAINER.height,
      };
    case 'windows':
      return { x: 0, y: 0, width: width - 3 * WINDOWS_BUTTON_WIDTH, height: OVERLAY_HEIGHT };
    case 'linux-right':
      return { x: 0, y: 0, width: width - 3 * LINUX_BUTTON_WIDTH, height: OVERLAY_HEIGHT };
    case 'linux-left':
      return {
        x: 3 * LINUX_BUTTON_WIDTH,
        y: 0,
        width: width - 3 * LINUX_BUTTON_WIDTH,
        height: OVERLAY_HEIGHT,
      };
  }
}

/**
 * A stand-in for `navigator.windowControlsOverlay`: always visible, its rect
 * follows `width()`, and it fires `geometrychange` on `notify()` (the
 * decorator calls it when the story frame resizes, as Chromium does when the
 * window resizes).
 */
export function createSimulatedOverlay(
  variant: WindowControlsVariant,
  width: () => number,
): WindowControlsOverlayLike & { notify(): void } {
  const target = new EventTarget();
  return {
    visible: true,
    getTitlebarAreaRect: () => simulatedTitlebarAreaRect(variant, width()),
    addEventListener: (type, listener) => target.addEventListener(type, listener),
    removeEventListener: (type, listener) => target.removeEventListener(type, listener),
    notify: () => target.dispatchEvent(new Event('geometrychange')),
  };
}

/** The macOS lights: fill and the 1 px darker rim. */
const LIGHTS = [
  { name: 'close', fill: '#ff5f57', rim: '#e0443e' },
  { name: 'minimize', fill: '#febc2e', rim: '#dea123' },
  { name: 'zoom', fill: '#28c840', rim: '#1aab29' },
];

function TrafficLights(props: { position: 'fixed' | 'absolute' }): JSX.Element {
  return (
    <div
      aria-hidden="true"
      data-testid="simulated-window-controls"
      data-variant="macos"
      style={{
        position: props.position,
        // The first light's top-left corner: trafficLightPosition + 1 px
        // (the 14 px frame around the 12 px light).
        left: '17px',
        top: '26px',
        display: 'flex',
        gap: '8px',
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
              width: '12px',
              height: '12px',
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

/** The 10 px glyphs of minimize, maximize and close (both Windows and Electron's Linux buttons). */
function CaptionGlyph(props: { kind: 'minimize' | 'maximize' | 'close' }): JSX.Element {
  return (
    <svg width="10" height="10" viewBox="0 0 10 10" fill="none" stroke="currentColor">
      <Show when={props.kind === 'minimize'}>
        <path d="M0 5.5h10" />
      </Show>
      <Show when={props.kind === 'maximize'}>
        <rect x="0.5" y="0.5" width="9" height="9" />
      </Show>
      <Show when={props.kind === 'close'}>
        <path d="M0.5 0.5l9 9M9.5 0.5l-9 9" />
      </Show>
    </svg>
  );
}

/**
 * Windows' and Linux's buttons: as tall as the overlay, on the overlay's
 * colours, which the app sets from the theme (the bar's `--surface-chrome`
 * and `--text-secondary`).
 */
function CaptionButtons(props: {
  variant: 'windows' | 'linux-right' | 'linux-left';
  position: 'fixed' | 'absolute';
}): JSX.Element {
  const width = () => (props.variant === 'windows' ? WINDOWS_BUTTON_WIDTH : LINUX_BUTTON_WIDTH);
  const left = () => props.variant === 'linux-left';
  return (
    <div
      aria-hidden="true"
      data-testid="simulated-window-controls"
      data-variant={props.variant}
      style={{
        position: props.position,
        top: '0px',
        ...(left() ? { left: '0px' } : { right: '0px' }),
        display: 'flex',
        height: `${OVERLAY_HEIGHT}px`,
        background: 'var(--surface-chrome)',
        color: 'var(--text-secondary)',
        'z-index': 2147483647,
        'pointer-events': 'none',
      }}
    >
      <For each={['minimize', 'maximize', 'close'] as const}>
        {kind => (
          <span
            data-button={kind}
            style={{
              display: 'flex',
              'align-items': 'center',
              'justify-content': 'center',
              width: `${width()}px`,
              height: '100%',
            }}
          >
            <CaptionGlyph kind={kind} />
          </span>
        )}
      </For>
    </div>
  );
}

/**
 * The variant's controls, drawn where the OS draws them: `fixed` at the story
 * frame's corner (a whole-window story), `absolute` in a positioned box (a
 * story that shows several bars side by side).
 */
export function SimulatedWindowControls(props: {
  variant: WindowControlsVariant;
  position?: 'fixed' | 'absolute';
}): JSX.Element {
  const position = () => props.position ?? 'fixed';
  return (
    <Show
      when={props.variant !== 'macos' && props.variant}
      fallback={<TrafficLights position={position()} />}
    >
      {variant => (
        <CaptionButtons
          variant={variant() as 'windows' | 'linux-right' | 'linux-left'}
          position={position()}
        />
      )}
    </Show>
  );
}
