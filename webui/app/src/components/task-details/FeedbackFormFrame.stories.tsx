/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A question form in the WebUI's sandboxed frame (FeedbackFormFrame), on its
 * own: no task, no session, no recording. The frame tells the form the
 * WebUI's theme in `init` and again on every switch (`ah.feedback.theme`,
 * specs/Design-System/UI-Kit.md § How the tokens arrive), so switching the
 * toolbar's theme recolours the open form without a reload.
 *
 * - `KitForm`: the `portable-decision` template, markup only.
 * - `ScriptedForm`: the `chart-with-control` template, whose own script
 *   redraws the chart (outside the portable subset, still run in the sandbox).
 * - `IgnoresTheme`: a hand-written page that reads `init` once and ignores
 *   theme changes: it keeps the theme it opened with and still submits.
 *
 * The question kit's browser check (scripts/question-kit-visual-check.ts)
 * drives these stories.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { createSignal, type JSX } from 'solid-js';

import { feedbackContentPath } from '../../stories/fixtures/feedback-templates';
import { FeedbackFormFrame } from './FeedbackFormFrame';

const TASK_ID = 'task-question-kit';

/** A page with no kit: it takes the theme from `init` once, and submits by hand. */
const IGNORES_THEME_PAGE = `<!doctype html><html><head><meta charset="utf-8" /><style>
  html { background: #0b1220; color: #e5e7eb; font: 14px sans-serif; }
  html[data-theme='light'] { background: #ffffff; color: #111827; }
</style></head><body><p>A hand-written form.</p><button id="go">Send</button><script>
  var id = 'fb-ignores-theme';
  var opened = null;
  function post(type, payload) {
    parent.postMessage({ protocol: 'ah.feedback.v1', version: '1.0.0', type: type, feedbackId: id, payload: payload }, '*');
  }
  window.addEventListener('message', function (e) {
    var m = e.data;
    if (m && m.type === 'ah.feedback.init' && opened === null) {
      opened = m.payload.theme;
      document.documentElement.setAttribute('data-theme', opened);
    }
  });
  document.getElementById('go').addEventListener('click', function () { post('ah.feedback.submit', { response: { sent: true } }); });
  post('ah.feedback.ready', {});
</script></body></html>`;

function FrameStory(props: { src: string; feedbackId: string; title: string }): JSX.Element {
  const [response, setResponse] = createSignal<unknown>(null);
  return (
    <div class="min-h-screen bg-surface-page p-gutter-page">
      <div class="mx-auto max-w-[720px] rounded-lg border border-bdr bg-surface-popup p-3">
        <FeedbackFormFrame
          src={props.src}
          feedbackId={props.feedbackId}
          taskId={TASK_ID}
          title={props.title}
          onSubmit={setResponse}
          testId="question-kit-frame"
        />
        <pre class="mt-3 text-xs text-secondary" data-testid="question-kit-response">
          {response() === null ? '' : JSON.stringify(response())}
        </pre>
      </div>
    </div>
  );
}

const meta = {
  title: 'Components/TaskDetails/FeedbackFormFrame',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

export const KitForm: Story = {
  render: () => (
    <FrameStory
      src={feedbackContentPath(TASK_ID, 'fb-log-retention')}
      feedbackId="fb-log-retention"
      title="How long should the build logs be kept?"
    />
  ),
};

export const ScriptedForm: Story = {
  render: () => (
    <FrameStory
      src={feedbackContentPath(TASK_ID, 'fb-memory-plot')}
      feedbackId="fb-memory-plot"
      title="How much memory may the indexer use?"
    />
  ),
};

export const IgnoresTheme: Story = {
  render: () => (
    <FrameStory
      src={`data:text/html;charset=utf-8,${encodeURIComponent(IGNORES_THEME_PAGE)}`}
      feedbackId="fb-ignores-theme"
      title="A hand-written form"
    />
  ),
};
