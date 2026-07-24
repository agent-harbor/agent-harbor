// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

export const FEEDBACK_PROTOCOL = 'ah.feedback.v1';

export type FeedbackIframeMessageType =
  | 'ah.feedback.ready'
  | 'ah.feedback.resize'
  | 'ah.feedback.submit'
  | 'ah.feedback.cancel'
  | 'ah.feedback.log';

export const FEEDBACK_PARENT_INIT_TYPE = 'ah.feedback.init';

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
    return (
      isRecord(data['payload']) && Object.prototype.hasOwnProperty.call(data['payload'], 'response')
    );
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
      case 'ah.feedback.submit':
        callbacks.onSubmit((event.data.payload as { response: unknown }).response);
        break;
      case 'ah.feedback.cancel':
        callbacks.onCancel?.();
        break;
      case 'ah.feedback.log':
        callbacks.onLog?.(event.data.payload);
        break;
    }
  };
}
