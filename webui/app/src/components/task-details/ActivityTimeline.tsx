/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import {
  ActivityTimelineView,
  ActivityTimeline as SharedActivityTimeline,
  type ActivityTimelineProps,
  type ActivityTimelineViewProps,
} from '@agent-harbor/webui-shared/components/task-details/ActivityTimeline';

import { subscribeToSession } from '../../lib/sse-manager.js';

export { ActivityTimelineView };
export type { ActivityTimelineProps, ActivityTimelineViewProps };

export function ActivityTimeline(props: ActivityTimelineProps) {
  return (
    <SharedActivityTimeline
      {...props}
      subscribeToSessionEvents={props.subscribeToSessionEvents ?? subscribeToSession}
    />
  );
}

export default ActivityTimeline;
