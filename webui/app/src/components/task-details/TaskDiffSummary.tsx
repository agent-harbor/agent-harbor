/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import {
  TaskDiffSummary as SharedTaskDiffSummary,
  type TaskDiffSummaryProps,
} from '@agent-harbor/webui-shared/components/task-details/TaskDiffSummary';

import { apiClient } from '../../lib/api.js';

export type { TaskDiffSummaryProps };

export const TaskDiffSummary = (props: TaskDiffSummaryProps) => {
  if ('data' in props) {
    return <SharedTaskDiffSummary {...props} />;
  }

  return (
    <SharedTaskDiffSummary
      {...props}
      fetchSessionDiff={props.fetchSessionDiff ?? apiClient.diffSession}
    />
  );
};
