// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The feedback iframe `postMessage` contract: validation of messages from a
 * sandboxed agent-authored page and dispatch to the hosting renderer.
 *
 * Specified in specs/Agent-Feedback.md § "Iframe rendering and the
 * `postMessage` protocol". This is the single implementation; the WebUI
 * re-exports it and the editor extensions import it from
 * `@agent-harbor/webui-shared/lib/feedback-postmessage`, so annotated
 * responses are handled identically wherever the contract is rendered.
 */

import {
  annotationsFromResponse,
  appendAnnotationsToResponse,
  parseFeedbackAnnotations,
} from '../viewmodel/feedback-annotation-vm.js';
import { uiKitTokensFor } from './ui-kit-tokens.js';

export const FEEDBACK_PROTOCOL = 'ah.feedback.v1';

export type FeedbackIframeMessageType =
  | 'ah.feedback.ready'
  | 'ah.feedback.resize'
  | 'ah.feedback.submit'
  | 'ah.feedback.cancel'
  | 'ah.feedback.log';

export const FEEDBACK_PARENT_INIT_TYPE = 'ah.feedback.init';

/**
 * The feedback kit's tokens (assets/feedback-kit/feedback-kit.css) and the
 * WebUI token each one takes in `ah.feedback.init`'s `tokens`, so a custom
 * form follows every theme, not only dark/light (specs/Agent-Feedback.md,
 * specs/Design-System/Themes.md THM-4). The page is the popup surface the
 * WebUI frames it in; the main button is the theme's main action (Daylight's
 * green, not the brand blue); the chart series are the categorical lanes.
 *
 * Every row comes from the UI kit's one bridge, `UI_KIT_TOKENS` (./ui-kit-tokens.ts)
 * (specs/Design-System/UI-Kit.md § The token contract), restricted to the
 * tokens the feedback kit's stylesheet declares today. The four status names
 * the stylesheet still uses are mapped to the same WebUI tokens as their
 * tones; UIK-M2 renames them to `--ah-tone-*` with no aliases
 * (UI-Kit.md § Tones) and this becomes `uiKitTokensFor('feedback')`.
 */
const FEEDBACK_KIT_NAMES = [
  '--ah-card',
  '--ah-elevated',
  '--ah-inset',
  '--ah-input',
  '--ah-hover',
  '--ah-text',
  '--ah-text-secondary',
  '--ah-text-muted',
  '--ah-heading',
  '--ah-inverse',
  '--ah-border',
  '--ah-border-subtle',
  '--ah-brand',
  '--ah-brand-hover',
  '--ah-brand-light',
  '--ah-action',
  '--ah-action-hover',
  '--ah-action-text',
  '--ah-chart-1',
  '--ah-chart-2',
  '--ah-chart-3',
  '--ah-chart-4',
  '--ah-chart-5',
  '--ah-chart-6',
  '--ah-chart-grid',
  '--ah-chart-axis',
] as const;

/** The stylesheet's status names until UIK-M2, by the tone they become. */
const FEEDBACK_KIT_STATUS_TONES = {
  '--ah-success': '--ah-tone-success',
  '--ah-warning': '--ah-tone-waiting',
  '--ah-error': '--ah-tone-error',
  '--ah-active': '--ah-tone-warning',
} as const;

function feedbackKitTokens(): Readonly<Record<string, string>> {
  const bridge = uiKitTokensFor('feedback');
  const pick = (name: string): string => {
    const host = bridge[name];
    if (!host) throw new Error(`UI_KIT_TOKENS has no ${name}`);
    return host;
  };
  const tokens: Record<string, string> = { '--ah-page': pick('--ah-page') };
  for (const name of FEEDBACK_KIT_NAMES) tokens[name] = pick(name);
  for (const [name, tone] of Object.entries(FEEDBACK_KIT_STATUS_TONES)) tokens[name] = pick(tone);
  return Object.freeze(tokens);
}

export const FEEDBACK_KIT_TOKENS: Readonly<Record<string, string>> = feedbackKitTokens();

/** The theme part of `ah.feedback.init`'s payload. */
export interface FeedbackInitTheme {
  /** The theme's base, as before: what an older kit or page keys on. */
  theme: 'dark' | 'light';
  /** The theme's id (`fjord`, `daylight`, ...; specs/Design-System/Themes.md). */
  themeId?: string;
  /** The kit's tokens (`--ah-*`) resolved in the host's theme. */
  tokens?: Record<string, string>;
}

/**
 * The theme a feedback page is told in `init`, read from the host's root:
 * its base (the `light` class), its id (`data-theme`) and the kit's tokens
 * resolved from the host's computed style.
 */
export function feedbackInitTheme(root: HTMLElement): FeedbackInitTheme {
  const theme = root.classList.contains('light') ? 'light' : 'dark';
  const themeId = root.getAttribute('data-theme') ?? undefined;
  const style = root.ownerDocument.defaultView?.getComputedStyle(root);
  const tokens: Record<string, string> = {};
  for (const [kit, host] of Object.entries(FEEDBACK_KIT_TOKENS)) {
    const value = style?.getPropertyValue(host).trim();
    if (value) tokens[kit] = value;
  }
  return {
    theme,
    ...(themeId ? { themeId } : {}),
    ...(Object.keys(tokens).length > 0 ? { tokens } : {}),
  };
}

export interface FeedbackIframeMessage {
  protocol: typeof FEEDBACK_PROTOCOL;
  version?: string;
  type: FeedbackIframeMessageType;
  feedbackId: string;
  payload?: unknown;
}

export interface FeedbackMessageCallbacks {
  expectedOrigin: string;
  feedbackId: string;
  /**
   * The hosted iframe window, or a resolver for it.
   *
   * Use a resolver when hydration can replace the iframe after the message
   * handler mounts. Resolving for every message keeps the source check bound to
   * the currently rendered iframe rather than a stale WindowProxy.
   */
  iframeWindow?: Window | null | undefined | (() => Window | null | undefined);
  onReady?: () => void;
  onResize?: (size: { width?: number; height?: number }) => void;
  /**
   * The user submitted. `response` is the payload to POST to `.../respond`:
   * when the page sent `annotations` beside its response they have already
   * been validated and merged into `response.annotations`.
   */
  onSubmit: (response: unknown) => void;
  onCancel?: () => void;
  onLog?: (payload: unknown) => void;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null;
}

function isKnownMessageType(type: unknown): type is FeedbackIframeMessageType {
  return (
    type === 'ah.feedback.ready' ||
    type === 'ah.feedback.resize' ||
    type === 'ah.feedback.submit' ||
    type === 'ah.feedback.cancel' ||
    type === 'ah.feedback.log'
  );
}

/**
 * The response an `ah.feedback.submit` payload asks the parent to record, with
 * any `payload.annotations` validated and merged into `response.annotations`.
 *
 * Returns `null` for a payload that must be dropped: no `response`, or
 * annotations that are present but malformed (or cannot be attached to a
 * non-object response). Dropping beats forwarding the response without its
 * marks, which would deliver remarks stripped of their subjects.
 */
export function submittedResponse(payload: unknown): { response: unknown } | null {
  if (!isRecord(payload) || !Object.prototype.hasOwnProperty.call(payload, 'response')) {
    return null;
  }
  const response = payload['response'];
  // Annotations the page placed directly under `response.annotations` follow
  // the same rules as the envelope field.
  if (annotationsFromResponse(response) === null) {
    return null;
  }
  if (payload['annotations'] === undefined) {
    return { response };
  }
  const annotations = parseFeedbackAnnotations(payload['annotations']);
  if (annotations === null) {
    return null;
  }
  const merged = appendAnnotationsToResponse(response, annotations);
  return merged.ok ? { response: merged.response } : null;
}

export function isValidFeedbackIframeMessage(
  data: unknown,
  feedbackId: string,
): data is FeedbackIframeMessage {
  if (!isRecord(data)) {
    return false;
  }
  if (data['protocol'] !== FEEDBACK_PROTOCOL || data['feedbackId'] !== feedbackId) {
    return false;
  }
  if (!isKnownMessageType(data['type'])) {
    return false;
  }
  if (data['version'] !== undefined && data['version'] !== '1.0.0') {
    return false;
  }
  if (data['type'] === 'ah.feedback.submit') {
    return submittedResponse(data['payload']) !== null;
  }
  if (data['type'] === 'ah.feedback.resize' && data['payload'] !== undefined) {
    if (!isRecord(data['payload'])) {
      return false;
    }
    const width = data['payload']['width'];
    const height = data['payload']['height'];
    const widthOk = width === undefined || (typeof width === 'number' && Number.isFinite(width));
    const heightOk =
      height === undefined || (typeof height === 'number' && Number.isFinite(height));
    return widthOk && heightOk;
  }
  return true;
}

export function createFeedbackMessageHandler(callbacks: FeedbackMessageCallbacks) {
  return (event: MessageEvent) => {
    if (event.origin !== callbacks.expectedOrigin) {
      return;
    }
    const expectedIframeWindow =
      typeof callbacks.iframeWindow === 'function'
        ? callbacks.iframeWindow()
        : callbacks.iframeWindow;
    if (callbacks.iframeWindow !== undefined && event.source !== expectedIframeWindow) {
      return;
    }
    if (!isValidFeedbackIframeMessage(event.data, callbacks.feedbackId)) {
      return;
    }

    switch (event.data.type) {
      case 'ah.feedback.ready':
        callbacks.onReady?.();
        break;
      case 'ah.feedback.resize': {
        const payload = isRecord(event.data.payload) ? event.data.payload : {};
        const size: { width?: number; height?: number } = {};
        if (typeof payload['width'] === 'number') {
          size.width = payload['width'];
        }
        if (typeof payload['height'] === 'number') {
          size.height = payload['height'];
        }
        callbacks.onResize?.(size);
        break;
      }
      case 'ah.feedback.submit': {
        // Validated above; recomputed here so the handler forwards exactly
        // the merged payload the validation accepted.
        const submitted = submittedResponse(event.data.payload);
        if (submitted) {
          callbacks.onSubmit(submitted.response);
        }
        break;
      }
      case 'ah.feedback.cancel':
        callbacks.onCancel?.();
        break;
      case 'ah.feedback.log':
        callbacks.onLog?.(event.data.payload);
        break;
    }
  };
}
