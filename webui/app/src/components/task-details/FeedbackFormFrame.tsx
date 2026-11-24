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
 * (`ah.feedback.resize`, capped). Full screen (`fit`) it is laid out at its
 * reference frame and scaled to the box it is given.
 */

import { Show, createSignal, onCleanup, onMount, type JSX } from 'solid-js';

import {
  createFeedbackMessageHandler,
  FEEDBACK_PARENT_INIT_TYPE,
  FEEDBACK_PROTOCOL,
} from './feedback-postmessage';

/** A sandboxed frame without `allow-same-origin` posts from the opaque origin. */
const SANDBOXED_IFRAME_ORIGIN = 'null';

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
    const handler = createFeedbackMessageHandler({
      expectedOrigin: SANDBOXED_IFRAME_ORIGIN,
      feedbackId: props.feedbackId,
      iframeWindow: () => frame?.contentWindow,
      onReady: () => {
        frame?.contentWindow?.postMessage(
          {
            protocol: FEEDBACK_PROTOCOL,
            version: '1.0.0',
            type: FEEDBACK_PARENT_INIT_TYPE,
            feedbackId: props.feedbackId,
            payload: {
              taskId: props.taskId,
              feedbackId: props.feedbackId,
              locale: navigator.language,
              // The WebUI's theme is the `light` class on <html> (ThemeContext).
              theme: document.documentElement.classList.contains('light') ? 'light' : 'dark',
              context: props.context,
            },
          },
          '*',
        );
      },
      onResize: size => {
        if (size.height && size.height >= 120 && size.height <= 1200) {
          setHeight(size.height);
          props.onHeight?.(size.height);
        }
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
          class="mt-3 block w-full rounded-md border border-bdr bg-surface-popup"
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
            class="absolute left-0 top-0 block border-0 bg-surface-popup"
            style={{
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
