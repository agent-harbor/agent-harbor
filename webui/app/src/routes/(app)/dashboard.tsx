/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Title, Meta } from '@solidjs/meta';
import { TaskFeed } from '../../components/task-feed/TaskFeed';

export default function Dashboard() {
  return (
    <>
      <Title>Agent Harbor — Dashboard</Title>
      <Meta
        name="description"
        content="Create and manage AI agent coding sessions with real-time monitoring"
      />
      <TaskFeed
        onDraftTaskCreated={taskId => {
          console.log(`Task created: ${taskId}`);
        }}
      />
    </>
  );
}
