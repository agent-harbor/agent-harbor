// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { Component, Show, createSignal } from 'solid-js';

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
    <div
      style={{
        padding: '12px',
        border: '1px solid #ffc107',
        'border-radius': '8px',
        'background-color': '#fffdf5',
      }}
    >
      <p style={{ 'font-weight': '600', 'margin-top': '0' }}>{props.question}</p>

      <Show when={props.contentUrl}>
        <a
          href={props.contentUrl}
          target="_blank"
          rel="noopener noreferrer"
          style={{ 'font-size': '12px', color: '#007bff' }}
        >
          View detailed content →
        </a>
      </Show>

      {/* Confirmation: Approve / Reject */}
      <Show when={props.feedbackType === 'confirmation'}>
        <div style={{ display: 'flex', gap: '8px', 'margin-top': '8px' }}>
          <button
            onClick={() => handleConfirm(true)}
            style={{
              padding: '6px 16px',
              'background-color': '#28a745',
              color: 'white',
              border: 'none',
              'border-radius': '4px',
              cursor: 'pointer',
            }}
          >
            Approve
          </button>
          <button
            onClick={() => handleConfirm(false)}
            style={{
              padding: '6px 16px',
              'background-color': '#dc3545',
              color: 'white',
              border: 'none',
              'border-radius': '4px',
              cursor: 'pointer',
            }}
          >
            Reject
          </button>
        </div>
      </Show>

      {/* Options: Radio buttons */}
      <Show when={props.feedbackType === 'options' && props.options}>
        <div style={{ 'margin-top': '8px' }}>
          {props.options?.map(opt => (
            <label
              style={{
                display: 'block',
                padding: '4px 0',
                cursor: 'pointer',
              }}
            >
              <input
                type="radio"
                name={`feedback-${props.feedbackId}`}
                value={opt.id}
                onChange={() => setSelectedOption(opt.id)}
              />{' '}
              {opt.label}
            </label>
          ))}
          <button
            onClick={handleOptionSelect}
            disabled={!selectedOption()}
            style={{
              'margin-top': '8px',
              padding: '6px 16px',
              'background-color': '#007bff',
              color: 'white',
              border: 'none',
              'border-radius': '4px',
              cursor: 'pointer',
            }}
          >
            Submit
          </button>
        </div>
      </Show>

      {/* Question: Text area */}
      <Show when={props.feedbackType === 'question'}>
        <div style={{ 'margin-top': '8px' }}>
          <textarea
            value={textResponse()}
            onInput={e => setTextResponse(e.currentTarget.value)}
            placeholder="Type your response..."
            style={{
              width: '100%',
              'min-height': '80px',
              padding: '8px',
              border: '1px solid #ced4da',
              'border-radius': '4px',
              'font-family': 'inherit',
            }}
          />
          <button
            onClick={handleTextSubmit}
            disabled={!textResponse()}
            style={{
              'margin-top': '4px',
              padding: '6px 16px',
              'background-color': '#007bff',
              color: 'white',
              border: 'none',
              'border-radius': '4px',
              cursor: 'pointer',
            }}
          >
            Submit
          </button>
        </div>
      </Show>

      {/* Information: Acknowledge */}
      <Show when={props.feedbackType === 'information'}>
        <button
          onClick={() => props.onRespond(props.feedbackId, { acknowledged: true })}
          style={{
            'margin-top': '8px',
            padding: '6px 16px',
            'background-color': '#6c757d',
            color: 'white',
            border: 'none',
            'border-radius': '4px',
            cursor: 'pointer',
          }}
        >
          Acknowledged
        </button>
      </Show>
    </div>
  );
};

export default FeedbackResponse;
