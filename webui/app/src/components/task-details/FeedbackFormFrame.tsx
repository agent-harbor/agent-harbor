// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * A `custom_form` page: the agent's HTML in a sandboxed iframe
 * (`sandbox="allow-scripts"`), talking to the page only through the
 * `postMessage` protocol (specs/Agent-Feedback.md § Iframe rendering and the
 * `postMessage` protocol). Each frame has its own message handler, bound to
 * its own window and the sandbox's opaque origin, so the same form works
 * inline and full screen, and can submit from either.
 *
 * Inline the frame is the form's width and as tall as the page asks
 * (`ah.feedback.resize`, clamped to 120–1200 px), and no taller than the
 * open form has room for: it is a flex item that shrinks (to 120 px at
 * least), the page then scrolls inside it and the kit keeps its submit row
 * at the frame's bottom edge (feedback.md FB-28). Full screen (`fit`) it is
 * laid out at its reference frame and scaled to the box it is given.
 *
 * The form follows the WebUI's theme while it is open: `init` carries the
 * theme of the moment, and each change after it (the root's `data-theme`,
 * `light` class or token overrides) is posted as `ah.feedback.theme`
 * (specs/Design-System/UI-Kit.md § How the tokens arrive).
 */

import { Show, createSignal, onCleanup, onMount, type JSX } from 'solid-js';

import {
  createFeedbackMessageHandler,
  feedbackInitTheme,
  FEEDBACK_PARENT_INIT_TYPE,
  FEEDBACK_PARENT_THEME_TYPE,
  FEEDBACK_PROTOCOL,
} from '@agent-harbor/webui-shared/lib/feedback-postmessage';

/**
 * The WebUI's sans face (app.css), handed to the page in `init`: a sandboxed
 * page has an opaque origin and cannot fetch the host's font itself, so the
 * kit would fall back to the platform's sans beside the host's Manrope.
 */
const HOST_FONT = {
  family: 'Manrope',
  url: '/fonts/Manrope-VariableFont_wght.ttf',
  weight: '200 800',
};
let hostFontData: Promise<ArrayBuffer | null> | undefined;
function loadHostFont(): Promise<ArrayBuffer | null> {
  hostFontData ??=
    typeof fetch === 'function'
      ? fetch(HOST_FONT.url)
          .then(response => (response.ok ? response.arrayBuffer() : null))
          .catch(() => null)
      : Promise.resolve(null);
  return hostFontData;
}

/** A sandboxed frame without `allow-same-origin` posts from the opaque origin. */
const SANDBOXED_IFRAME_ORIGIN = 'null';
/** The heights a page may ask for (specs/Agent-Feedback.md, `ah.feedback.resize`). */
const MIN_FRAME_HEIGHT_PX = 120;
const MAX_FRAME_HEIGHT_PX = 1200;

export interface FeedbackFormFrameProps {
  src: string;
  feedbackId: string;
  taskId?: string | undefined;
  context?: unknown;
  title: string;
  onSubmit: (response: unknown) => void;
  onCancel?: (() => void) | undefined;
  /** The page's own height requests (`ah.feedback.resize`), within the caps. */
  onHeight?: ((height: number) => void) | undefined;
  /**
   * Full screen: the page is laid out at `reference` and scaled to `box`.
   * Absent: inline, the form's width, as tall as the page asks.
   */
  fit?: { reference: { width: number; height: number }; box: { width: number; height: number } };
  testId?: string;
}

export function FeedbackFormFrame(props: FeedbackFormFrameProps): JSX.Element {
  const [height, setHeight] = createSignal(360);
  let frame: HTMLIFrameElement | undefined;

  onMount(() => {
    if (typeof window === 'undefined') return;
    const root = document.documentElement;
    // The theme the page was last told (init or a change), so an attribute
    // write that changes nothing sends nothing.
    let toldTheme: string | undefined;
    const post = (type: string, payload: unknown) =>
      frame?.contentWindow?.postMessage(
        {
          protocol: FEEDBACK_PROTOCOL,
          version: '1.0.0',
          type,
          feedbackId: props.feedbackId,
          payload,
        },
        '*',
      );
    const themeObserver =
      typeof MutationObserver === 'function'
        ? new MutationObserver(() => {
            if (toldTheme === undefined) return; // not initialized yet: init will carry it
            const theme = feedbackInitTheme(root);
            const key = JSON.stringify(theme);
            if (key === toldTheme) return;
            toldTheme = key;
            post(FEEDBACK_PARENT_THEME_TYPE, theme);
          })
        : undefined;
    themeObserver?.observe(root, {
      attributes: true,
      attributeFilter: ['data-theme', 'class', 'style'],
    });
    onCleanup(() => themeObserver?.disconnect());
    const handler = createFeedbackMessageHandler({
      expectedOrigin: SANDBOXED_IFRAME_ORIGIN,
      feedbackId: props.feedbackId,
      iframeWindow: () => frame?.contentWindow,
      onReady: () => {
        void loadHostFont().then(font => {
          // The WebUI's theme (ThemeContext): its base, its id and the kit's
          // tokens resolved in it, so the form follows every theme.
          const theme = feedbackInitTheme(root);
          toldTheme = JSON.stringify(theme);
          post(FEEDBACK_PARENT_INIT_TYPE, {
            taskId: props.taskId,
            feedbackId: props.feedbackId,
            locale: navigator.language,
            ...theme,
            ...(font
              ? { font: { family: HOST_FONT.family, weight: HOST_FONT.weight, data: font } }
              : {}),
            context: props.context,
          });
        });
      },
      onResize: size => {
        if (!size.height || !Number.isFinite(size.height)) return;
        const clamped = Math.min(MAX_FRAME_HEIGHT_PX, Math.max(MIN_FRAME_HEIGHT_PX, size.height));
        setHeight(clamped);
        props.onHeight?.(clamped);
      },
      onSubmit: response => props.onSubmit(response),
      onCancel: () => props.onCancel?.(),
    });
    window.addEventListener('message', handler);
    onCleanup(() => window.removeEventListener('message', handler));
  });

  return (
    <Show
      when={props.fit}
      fallback={
        <iframe
          ref={frame}
          src={props.src}
          title={props.title}
          sandbox="allow-scripts"
          style={{ height: `${height()}px` }}
          // No frame of its own: the open question row around it is the
          // container (one boundary per separation, Design-System.md "Borders").
          class="mt-3 block min-h-[120px] w-full shrink border-0 bg-surface-popup"
          data-testid={props.testId}
        />
      }
    >
      {fit => (
        <div
          class="relative overflow-hidden rounded-md border border-bdr bg-surface-popup"
          style={{ width: `${fit().box.width}px`, height: `${fit().box.height}px` }}
          data-testid={props.testId}
        >
          <iframe
            ref={frame}
            src={props.src}
            title={props.title}
            sandbox="allow-scripts"
            class="absolute top-0 block border-0 bg-surface-popup"
            // Physical `left` on purpose: the scale's origin is the top-left
            // corner (`0 0`), in either reading direction.
            style={{
              left: '0',
              width: `${fit().reference.width}px`,
              height: `${fit().reference.height}px`,
              transform: `scale(${fit().box.width / Math.max(1, fit().reference.width)})`,
              'transform-origin': '0 0',
            }}
          />
        </div>
      )}
    </Show>
  );
}
