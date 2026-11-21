/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Full screen for everything a question presents (specs/Agent-Feedback.md
 * § WebUI presentation): the keys (`←` / `→` with captions and option labels,
 * `Escape` restoring the focus), the 1:1 toggle, choosing a candidate of a
 * variant comparison (side by side or one at a time), which sets
 * `selectedOptions` as the form does, and the `custom_form` answering from
 * full screen through the same sandbox and origin checks.
 */

import { cleanup, fireEvent, render, screen, within } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { FeedbackResponseItem } from '@agent-harbor/rest-client';

import {
  feedbackPresentedItems,
  fitScale,
  variantCandidates,
  type PresentedRequest,
} from '@agent-harbor/webui-shared/viewmodel/feedback-presentation-vm';
import { richQuestionExamples } from '../../../stories/fixtures/feedback';
import { FeedbackResponse } from '../FeedbackResponse';

afterEach(cleanup);

const examples = () => richQuestionExamples('session-1');
/** A stand-in request as the presentation viewmodel reads it. */
const asRequest = (item: FeedbackResponseItem, contentUrl?: string): PresentedRequest =>
  ({ ...item, ...(contentUrl ? { contentUrl } : {}) }) as unknown as PresentedRequest;
const example = (id: string) => examples().find(item => item.id === id)!;

function renderRequest(item: FeedbackResponseItem) {
  const onRespond = vi.fn();
  const onCancel = vi.fn();
  render(() => (
    <FeedbackResponse
      feedbackId={item.id}
      taskId={item.taskId}
      feedbackType={item.type}
      question={item.question}
      {...(item.options ? { options: item.options as never } : {})}
      {...(item.attachments ? { attachments: item.attachments as never } : {})}
      {...(item.links?.content ? { contentUrl: item.links.content } : {})}
      onRespond={onRespond}
      onCancel={onCancel}
    />
  ));
  return { onRespond, onCancel };
}

const position = () => screen.getByTestId('feedback-fullscreen-position').textContent;

describe('what a question presents', () => {
  it('lists the form, then the attachments, then each option’s, resolved under the content directory', () => {
    const form = feedbackPresentedItems(asRequest(example('fb-memory-plot'), '/c/plot/'));
    expect(form.map(item => item.kind)).toEqual(['form']);
    const variants = feedbackPresentedItems(asRequest(example('fb-layout-variants'), '/c/v/'));
    expect(variants.map(item => [item.kind, item.optionLabel, item.src])).toEqual([
      ['url', 'A sidebar', '/c/v/previews/layout-a/index.html'],
      ['url', 'A top bar', '/c/v/previews/layout-b/index.html'],
      ['url', 'Cards', '/c/v/previews/layout-c/index.html'],
    ]);
    expect(variants[0]!.reference).toEqual({ width: 1280, height: 800 });
    expect(
      variantCandidates(asRequest(example('fb-layout-variants'))).map(c => c.optionId),
    ).toEqual(['a', 'b', 'c']);
    // A confirmation is no variant comparison.
    expect(variantCandidates(asRequest(example('fb-migration-confirm')))).toEqual([]);
    expect(fitScale({ width: 1280, height: 800 }, { width: 640, height: 800 })).toBe(0.5);
  });
});

describe('full screen', () => {
  it('walks the items with ← and →, with captions, and Escape returns the focus to the opener', () => {
    renderRequest(example('fb-migration-confirm'));
    const openers = screen.getAllByTestId('feedback-attachment-fullscreen');
    // The diff (a rendered page) and the diagram (an image) both open full screen.
    expect(openers).toHaveLength(2);
    openers[0]!.focus();
    fireEvent.click(openers[0]!);
    const viewer = screen.getByTestId('feedback-fullscreen');
    expect(position()).toBe('1 / 2');
    expect(screen.getByTestId('feedback-fullscreen-caption').textContent).toContain('The diff');
    expect(within(viewer).getByTestId('feedback-fullscreen-item').getAttribute('data-kind')).toBe(
      'url',
    );
    // The page is annotatable here as inline.
    expect(within(viewer).getByTestId('feedback-fullscreen-annotatable')).toBeTruthy();
    fireEvent.keyDown(document, { key: 'ArrowRight' });
    expect(position()).toBe('2 / 2');
    expect(within(viewer).getByTestId('feedback-fullscreen-item').getAttribute('data-kind')).toBe(
      'image',
    );
    fireEvent.keyDown(document, { key: 'ArrowRight' });
    expect(position()).toBe('1 / 2');
    fireEvent.keyDown(document, { key: 'ArrowLeft' });
    expect(position()).toBe('2 / 2');
    fireEvent.click(within(viewer).getByTestId('feedback-fullscreen-prev'));
    expect(position()).toBe('1 / 2');
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByTestId('feedback-fullscreen')).toBeNull();
    expect(document.activeElement).toBe(openers[0]);
  });

  it('fits to the screen, with a 1:1 toggle', () => {
    renderRequest(example('fb-migration-confirm'));
    fireEvent.click(screen.getAllByTestId('feedback-attachment-fullscreen')[1]!);
    const stage = screen.getByTestId('feedback-fullscreen-stage');
    const toggle = screen.getByTestId('feedback-fullscreen-scale');
    expect(stage.getAttribute('data-scale')).toBe('fit');
    expect(toggle.getAttribute('aria-pressed')).toBe('false');
    fireEvent.click(toggle);
    expect(stage.getAttribute('data-scale')).toBe('1:1');
    expect(toggle.getAttribute('aria-pressed')).toBe('true');
    // At 1:1 the image is drawn at its own size.
    const box = screen.getByTestId('feedback-fullscreen-annotatable');
    expect(box.style.width).toBe('960px');
    expect(box.style.height).toBe('480px');
  });

  it('opens a video full screen', () => {
    renderRequest(example('fb-release-demo'));
    fireEvent.click(screen.getByTestId('feedback-attachment-fullscreen'));
    expect(screen.getByTestId('feedback-fullscreen-video').getAttribute('src')).toBe(
      '/api/v1/tasks/task-oauth2/feedback/fb-release-demo/content/assets/demo.webm',
    );
  });

  it('chooses a candidate side by side, which sets selectedOptions as the form does', () => {
    const { onRespond } = renderRequest(example('fb-layout-variants'));
    fireEvent.click(screen.getByTestId('feedback-compare-side-by-side'));
    const viewer = screen.getByTestId('feedback-fullscreen');
    expect(viewer.getAttribute('data-mode')).toBe('side-by-side');
    const candidates = within(viewer).getAllByTestId('feedback-fullscreen-candidate');
    expect(candidates.map(c => c.getAttribute('data-option-id'))).toEqual(['a', 'b', 'c']);
    // Every candidate takes marks here too.
    expect(within(viewer).getAllByTestId('feedback-annotation-surface')).toHaveLength(3);
    fireEvent.click(within(candidates[1]!).getByTestId('feedback-fullscreen-candidate-choose'));
    expect(
      within(candidates[1]!)
        .getByTestId('feedback-fullscreen-candidate-choose')
        .getAttribute('aria-pressed'),
    ).toBe('true');
    // The form's radio follows.
    fireEvent.keyDown(document, { key: 'Escape' });
    const radio = document.querySelector<HTMLInputElement>('input[type="radio"][value="b"]')!;
    expect(radio.checked).toBe(true);
    fireEvent.click(screen.getByText('Submit'));
    expect(onRespond).toHaveBeenCalledWith('fb-layout-variants', { selectedOptions: ['b'] });
  });

  it('chooses one candidate at a time too, with its label, and submits from full screen', () => {
    const { onRespond } = renderRequest(example('fb-layout-variants'));
    fireEvent.click(screen.getAllByTestId('feedback-attachment-fullscreen')[2]!);
    expect(screen.getByTestId('feedback-fullscreen-option').textContent).toBe('Cards');
    fireEvent.keyDown(document, { key: 'ArrowLeft' });
    expect(screen.getByTestId('feedback-fullscreen-option').textContent).toBe('A top bar');
    fireEvent.click(screen.getByTestId('feedback-fullscreen-choose'));
    fireEvent.click(screen.getByTestId('feedback-fullscreen-send'));
    expect(onRespond).toHaveBeenCalledWith('fb-layout-variants', { selectedOptions: ['b'] });
  });

  it('keeps the custom form live: it answers from full screen, from its own sandboxed frame only', () => {
    const { onRespond, onCancel } = renderRequest(example('fb-memory-plot'));
    const inline = screen.getByTestId('feedback-form-frame') as HTMLIFrameElement;
    expect(inline.getAttribute('sandbox')).toBe('allow-scripts');
    expect(inline.getAttribute('src')).toBe(
      '/api/v1/tasks/task-oauth2/feedback/fb-memory-plot/content/',
    );
    fireEvent.click(screen.getByTestId('feedback-form-fullscreen'));
    const frame = screen
      .getByTestId('feedback-fullscreen-form')
      .querySelector('iframe') as HTMLIFrameElement;
    expect(frame.getAttribute('sandbox')).toBe('allow-scripts');
    const submit = (source: Window | null, origin = 'null') =>
      window.dispatchEvent(
        new MessageEvent('message', {
          origin,
          source,
          data: {
            protocol: 'ah.feedback.v1',
            type: 'ah.feedback.submit',
            feedbackId: 'fb-memory-plot',
            payload: { response: { memoryBudgetMb: 2048 } },
          },
        }),
      );
    // Another origin, or another window, is ignored.
    submit(frame.contentWindow, 'https://example.com');
    submit(window);
    expect(onRespond).not.toHaveBeenCalled();
    submit(frame.contentWindow);
    expect(onRespond).toHaveBeenCalledWith('fb-memory-plot', { memoryBudgetMb: 2048 });
    // The page's cancel closes full screen and the form.
    window.dispatchEvent(
      new MessageEvent('message', {
        origin: 'null',
        source: frame.contentWindow,
        data: {
          protocol: 'ah.feedback.v1',
          type: 'ah.feedback.cancel',
          feedbackId: 'fb-memory-plot',
        },
      }),
    );
    expect(screen.queryByTestId('feedback-fullscreen')).toBeNull();
    expect(onCancel).toHaveBeenCalled();
  });
});
