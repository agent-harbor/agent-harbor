// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { Component, Show, For, createSignal } from 'solid-js';

interface FeedbackResponseProps {
  feedbackId: string;
  feedbackType: 'confirmation' | 'options' | 'question' | 'information';
  question: string;
  options?: Array<{ id: string; label: string }>;
  contentUrl?: string;
  onRespond: (feedbackId: string, response: Record<string, unknown>) => void;
}

/** Inline feedback response form */
export const FeedbackResponse: Component<FeedbackResponseProps> = props => {
  const [textResponse, setTextResponse] = createSignal('');
  const [selectedOption, setSelectedOption] = createSignal<string | null>(null);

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

      <Show when={props.contentUrl}>
        <a
          href={props.contentUrl}
          target="_blank"
          rel="noopener noreferrer"
          class="text-cyan-400 text-xs hover:text-cyan-300"
        >
          View detailed content →
        </a>
      </Show>

      {/* Confirmation: Approve / Reject */}
      <Show when={props.feedbackType === 'confirmation'}>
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
      <Show when={props.feedbackType === 'options' && props.options}>
        <div class="mt-2">
          <For each={props.options}>
            {opt => (
              <label class="block py-1 text-gray-300 text-sm cursor-pointer">
                <input
                  type="radio"
                  name={`feedback-${props.feedbackId}`}
                  value={opt.id}
                  onChange={() => setSelectedOption(opt.id)}
                  class="mr-1"
                />{' '}
                {opt.label}
              </label>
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
      <Show when={props.feedbackType === 'question'}>
        <div class="mt-2">
          <textarea
            value={textResponse()}
            onInput={e => setTextResponse(e.currentTarget.value)}
            placeholder="Type your response..."
            class="bg-gray-800 border border-gray-700 text-gray-200 rounded p-2 text-sm w-full min-h-[80px] font-[inherit] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400"
          />
          <button
            onClick={handleTextSubmit}
            disabled={!textResponse()}
            class="mt-1 bg-cyan-500 hover:bg-cyan-400 text-gray-950 rounded px-4 py-1.5 text-sm cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400 transition-colors"
          >
            Submit
          </button>
        </div>
      </Show>

      {/* Information: Acknowledge */}
      <Show when={props.feedbackType === 'information'}>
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
