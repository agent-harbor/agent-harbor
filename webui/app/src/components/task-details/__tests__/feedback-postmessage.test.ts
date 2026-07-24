// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { describe, expect, it, vi } from 'vitest';
import { createFeedbackMessageHandler, FEEDBACK_PROTOCOL } from '../feedback-postmessage';

describe('custom feedback iframe postMessage validation', () => {
  it('test_feedback_iframe_postmessage_security', () => {
    const onSubmit = vi.fn();
    const onReady = vi.fn();
    const onResize = vi.fn();
    const expectedOrigin = 'https://api.example.test';
    const feedbackId = 'fb-123';

    const handler = createFeedbackMessageHandler({
      expectedOrigin,
      feedbackId,
      onSubmit,
      onReady,
      onResize,
    });

    const validSubmit = new MessageEvent('message', {
      origin: expectedOrigin,
      data: {
        protocol: FEEDBACK_PROTOCOL,
        version: '1.0.0',
        type: 'ah.feedback.submit',
        feedbackId,
        payload: { response: { name: 'Zoe', priority: 2 } },
      },
    });
    handler(validSubmit);
    expect(onSubmit).toHaveBeenCalledTimes(1);
    expect(onSubmit).toHaveBeenCalledWith({ name: 'Zoe', priority: 2 });

    const validReady = new MessageEvent('message', {
      origin: expectedOrigin,
      data: {
        protocol: FEEDBACK_PROTOCOL,
        version: '1.0.0',
        type: 'ah.feedback.ready',
        feedbackId,
      },
    });
    handler(validReady);
    expect(onReady).toHaveBeenCalledTimes(1);

    const validResize = new MessageEvent('message', {
      origin: expectedOrigin,
      data: {
        protocol: FEEDBACK_PROTOCOL,
        version: '1.0.0',
        type: 'ah.feedback.resize',
        feedbackId,
        payload: { height: 480 },
      },
    });
    handler(validResize);
    expect(onResize).toHaveBeenCalledWith({ height: 480, width: undefined });

    const droppedMessages = [
      new MessageEvent('message', {
        origin: 'https://evil.example.test',
        data: {
          protocol: FEEDBACK_PROTOCOL,
          version: '1.0.0',
          type: 'ah.feedback.submit',
          feedbackId,
          payload: { response: { pwned: true } },
        },
      }),
      new MessageEvent('message', {
        origin: expectedOrigin,
        data: 'not-an-envelope',
      }),
      new MessageEvent('message', {
        origin: expectedOrigin,
        data: {
          protocol: FEEDBACK_PROTOCOL,
          version: '1.0.0',
          type: 'ah.feedback.submit',
          feedbackId: 'wrong-feedback',
          payload: { response: { ignored: true } },
        },
      }),
      new MessageEvent('message', {
        origin: expectedOrigin,
        data: {
          protocol: 'ah.feedback.v2',
          version: '2.0.0',
          type: 'ah.feedback.submit',
          feedbackId,
          payload: { response: { ignored: true } },
        },
      }),
      new MessageEvent('message', {
        origin: expectedOrigin,
        data: {
          protocol: FEEDBACK_PROTOCOL,
          version: '1.0.0',
          type: 'ah.feedback.navigate',
          feedbackId,
          payload: { response: { ignored: true } },
        },
      }),
      new MessageEvent('message', {
        origin: expectedOrigin,
        data: {
          protocol: FEEDBACK_PROTOCOL,
          version: '1.0.0',
          type: 'ah.feedback.submit',
          feedbackId,
          payload: { notResponse: true },
        },
      }),
    ];

    for (const message of droppedMessages) {
      handler(message);
    }

    expect(onSubmit).toHaveBeenCalledTimes(1);
    expect(onReady).toHaveBeenCalledTimes(1);
    expect(onResize).toHaveBeenCalledTimes(1);
  });

  it('accepts opaque-origin sandbox messages only from the hosted iframe window', () => {
    const onSubmit = vi.fn();
    const feedbackId = 'fb-sandboxed';
    const handler = createFeedbackMessageHandler({
      expectedOrigin: 'null',
      feedbackId,
      iframeWindow: window,
      onSubmit,
    });

    handler(
      new MessageEvent('message', {
        origin: 'null',
        source: window,
        data: {
          protocol: FEEDBACK_PROTOCOL,
          version: '1.0.0',
          type: 'ah.feedback.submit',
          feedbackId,
          payload: { response: { deploy: true } },
        },
      }),
    );

    handler(
      new MessageEvent('message', {
        origin: 'null',
        source: null,
        data: {
          protocol: FEEDBACK_PROTOCOL,
          version: '1.0.0',
          type: 'ah.feedback.submit',
          feedbackId,
          payload: { response: { ignored: true } },
        },
      }),
    );

    expect(onSubmit).toHaveBeenCalledTimes(1);
    expect(onSubmit).toHaveBeenCalledWith({ deploy: true });
  });

  it('resolves the current iframe window after hydration replaces it', () => {
    const onSubmit = vi.fn();
    const feedbackId = 'fb-hydrated';
    const serverRenderedWindow = {} as Window;
    const hydratedWindow = {} as Window;
    let currentWindow = serverRenderedWindow;
    const handler = createFeedbackMessageHandler({
      expectedOrigin: 'null',
      feedbackId,
      iframeWindow: () => currentWindow,
      onSubmit,
    });

    currentWindow = hydratedWindow;
    handler(
      new MessageEvent('message', {
        origin: 'null',
        source: serverRenderedWindow,
        data: {
          protocol: FEEDBACK_PROTOCOL,
          version: '1.0.0',
          type: 'ah.feedback.submit',
          feedbackId,
          payload: { response: { stale: true } },
        },
      }),
    );
    handler(
      new MessageEvent('message', {
        origin: 'null',
        source: hydratedWindow,
        data: {
          protocol: FEEDBACK_PROTOCOL,
          version: '1.0.0',
          type: 'ah.feedback.submit',
          feedbackId,
          payload: { response: { deploy: true } },
        },
      }),
    );

    expect(onSubmit).toHaveBeenCalledTimes(1);
    expect(onSubmit).toHaveBeenCalledWith({ deploy: true });
  });
});
