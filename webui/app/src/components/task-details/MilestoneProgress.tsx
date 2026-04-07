// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { Component, For, Show, createResource } from 'solid-js';

interface MilestoneProgressProps {
  taskId: string;
  baseUrl: string;
}

interface MilestoneFileProgress {
  path: string;
  title: string;
  currentMilestone: string | null;
  status: string;
  milestones: Array<{
    id: string;
    title: string;
    status: string;
    deliverables: { done: number; total: number };
    verifications: { passing: number; failing: number; pending: number };
  }>;
  summary: {
    totalMilestones: number;
    completedMilestones: number;
    progressPercent: number;
    currentMilestoneTitle: string | null;
  };
}

interface MilestoneProgressResponse {
  taskId: string;
  files: MilestoneFileProgress[];
  pendingFeedback: Array<{
    feedbackId: string;
    feedbackType: string;
    question: string;
    status: string;
  }>;
}

const fetchMilestoneProgress = async (
  baseUrl: string,
  taskId: string,
): Promise<MilestoneProgressResponse> => {
  const resp = await fetch(`${baseUrl}/api/v1/tasks/${taskId}/milestones`);
  if (!resp.ok) throw new Error(`Failed to fetch milestone progress: ${resp.status}`);
  return resp.json();
};

const statusIcon = (status: string): string => {
  switch (status) {
    case 'completed':
      return '\u2705';
    case 'in_progress':
      return '\uD83D\uDD04';
    case 'planned':
      return '\u2B1C';
    case 'blocked':
      return '\uD83D\uDEAB';
    default:
      return '\u2B1C';
  }
};

const statusColor = (status: string): string => {
  switch (status) {
    case 'completed':
      return '#28a745';
    case 'in_progress':
      return '#007bff';
    case 'planned':
      return '#6c757d';
    case 'blocked':
      return '#dc3545';
    default:
      return '#6c757d';
  }
};

/** Compact progress bar for task cards */
export const MilestoneProgressBar: Component<MilestoneProgressProps> = props => {
  const [progress] = createResource(
    () => ({ baseUrl: props.baseUrl, taskId: props.taskId }),
    params => fetchMilestoneProgress(params.baseUrl, params.taskId),
  );

  return (
    <Show when={progress()} fallback={null}>
      {data => {
        const file = data().files[0]; // Primary milestone file
        if (!file) return null;

        return (
          <div class="milestone-progress-bar">
            {/* Progress bar */}
            <div
              style={{
                width: '100%',
                height: '4px',
                'background-color': '#e9ecef',
                'border-radius': '2px',
                overflow: 'hidden',
              }}
            >
              <div
                style={{
                  width: `${file.summary.progressPercent}%`,
                  height: '100%',
                  'background-color': '#007bff',
                  transition: 'width 0.3s ease',
                }}
              />
            </div>
            {/* Label */}
            <div
              style={{
                'font-size': '12px',
                color: '#6c757d',
                'margin-top': '2px',
              }}
            >
              {file.summary.currentMilestoneTitle
                ? `${file.currentMilestone}: ${file.summary.currentMilestoneTitle}`
                : `${file.summary.completedMilestones}/${file.summary.totalMilestones} milestones`}
            </div>
          </div>
        );
      }}
    </Show>
  );
};

/** Expanded milestone detail view */
export const MilestoneDetailView: Component<MilestoneProgressProps> = props => {
  const [progress] = createResource(
    () => ({ baseUrl: props.baseUrl, taskId: props.taskId }),
    params => fetchMilestoneProgress(params.baseUrl, params.taskId),
  );

  return (
    <Show when={progress()} fallback={<div>Loading milestones...</div>}>
      {data => (
        <div class="milestone-detail-view">
          <For each={data().files}>
            {file => (
              <div class="milestone-file">
                <h4>{file.title}</h4>
                <div style={{ 'margin-bottom': '8px' }}>
                  Progress: {file.summary.progressPercent}% ({file.summary.completedMilestones}/
                  {file.summary.totalMilestones} milestones)
                </div>
                <For each={file.milestones}>
                  {milestone => (
                    <div
                      style={{
                        padding: '8px',
                        'margin-bottom': '4px',
                        'border-left': `3px solid ${statusColor(milestone.status)}`,
                        'background-color': '#f8f9fa',
                      }}
                    >
                      <div>
                        {statusIcon(milestone.status)} <strong>{milestone.id}</strong>:{' '}
                        {milestone.title}
                      </div>
                      <div style={{ 'font-size': '12px', color: '#6c757d' }}>
                        Deliverables: {milestone.deliverables.done}/{milestone.deliverables.total} |
                        Tests: {milestone.verifications.passing} passing,{' '}
                        {milestone.verifications.failing} failing, {milestone.verifications.pending}{' '}
                        pending
                      </div>
                    </div>
                  )}
                </For>
              </div>
            )}
          </For>
        </div>
      )}
    </Show>
  );
};

export default MilestoneProgressBar;
