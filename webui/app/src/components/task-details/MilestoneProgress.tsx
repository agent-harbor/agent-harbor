/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import {
  MilestoneDetailView as SharedMilestoneDetailView,
  MilestoneProgressBar as SharedMilestoneProgressBar,
  type MilestoneDetailViewProps,
  type MilestoneProgressBarProps,
} from '@agent-harbor/webui-shared/components/task-details/MilestoneProgress';

import { apiClient } from '../../lib/api.js';

export type { MilestoneDetailViewProps, MilestoneProgressBarProps };

const fetchMilestones = (taskId: string) => apiClient.getTaskMilestones(taskId);

export const MilestoneProgressBar = (props: MilestoneProgressBarProps) => (
  <SharedMilestoneProgressBar
    {...props}
    fetchMilestones={props.fetchMilestones ?? fetchMilestones}
  />
);

export const MilestoneDetailView = (props: MilestoneDetailViewProps) => (
  <SharedMilestoneDetailView
    {...props}
    fetchMilestones={props.fetchMilestones ?? fetchMilestones}
  />
);

export default MilestoneProgressBar;
