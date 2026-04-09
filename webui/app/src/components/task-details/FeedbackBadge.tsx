// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { Component, Show } from 'solid-js';

interface FeedbackBadgeProps {
  pendingCount: number;
  onClick?: () => void;
}

/** Amber badge indicating feedback is required */
export const FeedbackBadge: Component<FeedbackBadgeProps> = props => {
  return (
    <Show when={props.pendingCount > 0}>
      <button
        onClick={props.onClick}
        style={{
          display: 'inline-flex',
          'align-items': 'center',
          gap: '4px',
          padding: '2px 8px',
          'background-color': '#fff3cd',
          color: '#856404',
          border: '1px solid #ffc107',
          'border-radius': '12px',
          'font-size': '12px',
          'font-weight': '600',
          cursor: 'pointer',
        }}
      >
        {'\u26A0'} Feedback Required
        <Show when={props.pendingCount > 1}>
          <span
            style={{
              'background-color': '#ffc107',
              color: '#000',
              'border-radius': '50%',
              width: '18px',
              height: '18px',
              display: 'inline-flex',
              'align-items': 'center',
              'justify-content': 'center',
              'font-size': '11px',
            }}
          >
            {props.pendingCount}
          </span>
        </Show>
      </button>
    </Show>
  );
};

export default FeedbackBadge;
