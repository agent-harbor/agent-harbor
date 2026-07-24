// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { Component, Show, For, createSignal, onCleanup, onMount } from 'solid-js';
import {
  createFeedbackMessageHandler,
  FEEDBACK_PARENT_INIT_TYPE,
  FEEDBACK_PROTOCOL,
} from './feedback-postmessage';

const SANDBOXED_IFRAME_ORIGIN = 'null';

interface FeedbackAttachment {
  type: 'image' | 'video' | 'url';
  src: string;
  width?: number;
  height?: number;
  caption?: string;
}

interface FeedbackOption {
  id: string;
  label: string;
  description?: string;
  attachments?: FeedbackAttachment[];
}

interface FeedbackResponseProps {
  feedbackId: string;
  taskId?: string;
  feedbackType: 'confirmation' | 'options' | 'question' | 'information' | 'custom_form';
  question: string;
  options?: FeedbackOption[];
  attachments?: FeedbackAttachment[];
  context?: unknown;
  contentUrl?: string;
  expiresAt?: string;
  onRespond: (feedbackId: string, response: unknown) => void;
}

function resolveAttachmentSrc(contentUrl: string | undefined, src: string): string {
  if (/^(https?:|data:|blob:)/i.test(src) || !contentUrl) {
    return src;
  }
  const base = contentUrl.endsWith('/') ? contentUrl : `${contentUrl}/`;
  return `${base}${src.replace(/^\/+/, '')}`;
}

const AttachmentList: Component<{
  attachments?: FeedbackAttachment[] | undefined;
  contentUrl?: string | undefined;
}> = props => (
  <Show when={props.attachments?.length}>
    <div class="mt-3 grid gap-3">
      <For each={props.attachments}>
        {attachment => (
          <figure class="m-0">
            <Show when={attachment.type === 'image'}>
              <img
                src={resolveAttachmentSrc(props.contentUrl, attachment.src)}
                alt={attachment.caption ?? ''}
                width={attachment.width}
                height={attachment.height}
                class="max-w-full rounded border border-gray-700 bg-gray-950"
              />
            </Show>
            <Show when={attachment.type === 'video'}>
              <video
                controls
                src={resolveAttachmentSrc(props.contentUrl, attachment.src)}
                width={attachment.width}
                height={attachment.height}
                class="max-w-full rounded border border-gray-700 bg-gray-950"
              />
            </Show>
            <Show when={attachment.type === 'url'}>
              <a
                href={resolveAttachmentSrc(props.contentUrl, attachment.src)}
                target="_blank"
                rel="noopener noreferrer"
                class="text-cyan-400 text-sm hover:text-cyan-300 break-all"
              >
                {attachment.caption ?? attachment.src}
              </a>
            </Show>
            <Show when={attachment.caption && attachment.type !== 'url'}>
              <figcaption class="text-xs text-gray-400 mt-1">{attachment.caption}</figcaption>
            </Show>
          </figure>
        )}
      </For>
    </div>
  </Show>
);

/** Inline feedback response form */
export const FeedbackResponse: Component<FeedbackResponseProps> = props => {
  const [textResponse, setTextResponse] = createSignal('');
  const [selectedOption, setSelectedOption] = createSignal<string | null>(null);
  const [iframeHeight, setIframeHeight] = createSignal(360);
  const feedbackType = () => props.feedbackType.toLowerCase().replace('customform', 'custom_form');
  let iframeRef: HTMLIFrameElement | undefined;

  onMount(() => {
    if (feedbackType() !== 'custom_form' || !props.contentUrl || typeof window === 'undefined') {
      return;
    }
    const handler = createFeedbackMessageHandler({
      expectedOrigin: SANDBOXED_IFRAME_ORIGIN,
      feedbackId: props.feedbackId,
      iframeWindow: () => iframeRef?.contentWindow,
      onReady: () => {
        iframeRef?.contentWindow?.postMessage(
          {
            protocol: FEEDBACK_PROTOCOL,
            version: '1.0.0',
            type: FEEDBACK_PARENT_INIT_TYPE,
            feedbackId: props.feedbackId,
            payload: {
              taskId: props.taskId,
              feedbackId: props.feedbackId,
              locale: navigator.language,
              theme: document.documentElement.dataset['theme'] ?? 'dark',
              context: props.context,
            },
          },
          '*',
        );
      },
      onResize: size => {
        if (size.height && size.height >= 120 && size.height <= 1200) {
          setIframeHeight(size.height);
        }
      },
      onSubmit: response => props.onRespond(props.feedbackId, response),
    });
    window.addEventListener('message', handler);
    onCleanup(() => window.removeEventListener('message', handler));
  });

  const handleConfirm = (confirmed: boolean) => {
    props.onRespond(props.feedbackId, { confirmed });
  };

  const handleOptionSelect = () => {
    const selected = selectedOption();
    if (selected) {
      props.onRespond(props.feedbackId, { selectedOptions: [selected] });
    }
  };

  const handleTextSubmit = () => {
    props.onRespond(props.feedbackId, { text: textResponse() });
  };

  return (
    <div class="bg-gray-900 border border-amber-500/30 rounded-lg p-4">
      <p class="text-gray-200 font-semibold mt-0">{props.question}</p>

      <AttachmentList attachments={props.attachments} contentUrl={props.contentUrl} />

      <Show when={feedbackType() === 'custom_form' && props.contentUrl}>
        <iframe
          ref={iframeRef}
          src={props.contentUrl}
          title={`Feedback form ${props.feedbackId}`}
          sandbox="allow-scripts"
          style={{ height: `${iframeHeight()}px` }}
          class="mt-3 w-full rounded border border-gray-700 bg-white"
        />
      </Show>

      {/* Confirmation: Approve / Reject */}
      <Show when={feedbackType() === 'confirmation'}>
        <div class="flex gap-2 mt-2">
          <button
            onClick={() => handleConfirm(true)}
            class="bg-green-600 hover:bg-green-500 text-white rounded px-4 py-1.5 text-sm cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400 transition-colors"
          >
            Approve
          </button>
          <button
            onClick={() => handleConfirm(false)}
            class="bg-red-600 hover:bg-red-500 text-white rounded px-4 py-1.5 text-sm cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400 transition-colors"
          >
            Reject
          </button>
        </div>
      </Show>

      {/* Options: Radio buttons */}
      <Show when={feedbackType() === 'options' && props.options}>
        <div class="mt-2">
          <For each={props.options}>
            {opt => (
              <div class="py-1">
                <label class="block text-gray-300 text-sm cursor-pointer">
                  <input
                    type="radio"
                    name={`feedback-${props.feedbackId}`}
                    value={opt.id}
                    onChange={() => setSelectedOption(opt.id)}
                    class="mr-1"
                  />{' '}
                  {opt.label}
                </label>
                <Show when={opt.description}>
                  <p class="ml-5 mt-0.5 mb-0 text-xs text-gray-400">{opt.description}</p>
                </Show>
                <div class="ml-5">
                  <AttachmentList attachments={opt.attachments} contentUrl={props.contentUrl} />
                </div>
              </div>
            )}
          </For>
          <button
            onClick={handleOptionSelect}
            disabled={!selectedOption()}
            class="mt-2 bg-cyan-500 hover:bg-cyan-400 text-gray-950 rounded px-4 py-1.5 text-sm cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400 transition-colors"
          >
            Submit
          </button>
        </div>
      </Show>

      {/* Question: Text area */}
      <Show when={feedbackType() === 'question'}>
        <div class="mt-2">
          <textarea
            value={textResponse()}
            onInput={e => setTextResponse(e.currentTarget.value)}
            placeholder="Type your response..."
            class="bg-gray-800 border border-gray-700 text-gray-200 rounded p-2 text-sm w-full min-h-[80px] font-[inherit] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400"
            data-testid="feedback-response-textarea"
          />
          <button
            onClick={handleTextSubmit}
            disabled={!textResponse()}
            class="mt-1 bg-cyan-500 hover:bg-cyan-400 text-gray-950 rounded px-4 py-1.5 text-sm cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400 transition-colors"
            data-testid="feedback-response-submit"
          >
            Submit
          </button>
        </div>
      </Show>

      {/* Information: Acknowledge */}
      <Show when={feedbackType() === 'information'}>
        <button
          onClick={() => props.onRespond(props.feedbackId, { acknowledged: true })}
          class="mt-2 bg-gray-700 hover:bg-gray-600 text-gray-300 rounded px-4 py-1.5 text-sm cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400 transition-colors"
        >
          Acknowledged
        </button>
      </Show>
    </div>
  );
};

export default FeedbackResponse;
