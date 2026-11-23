/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feed style `current`: today's production feed (`ActivityTimeline`) over the
 * same events, in the same frame, so "today" and each style are measured on
 * the same width (FST-15). As the task page passes it: the session's model
 * as the agent's name, a completed session.
 */

import { modelDisplayName } from '@agent-harbor/webui-shared/lib/model-display-name';
import type { SessionEvent } from '@agent-harbor/rest-client';

import { ActivityTimeline } from '../../../components/task-details/ActivityTimeline';
import type { FeedRendererProps } from './styles';

export function CurrentFeed(props: FeedRendererProps) {
  const model = () => props.source.agentModel;
  return (
    <ActivityTimeline
      sessionId={props.source.sessionId}
      sessionStatus="completed"
      agentName={modelDisplayName(model()) || undefined}
      agentModel={model()}
      initialEvents={(props.source.events as SessionEvent[]).map(event => ({
        ...event,
        sessionId: props.source.sessionId,
      }))}
      initialEventsOwnerSessionId={props.source.sessionId}
      subscribeToSessionEvents={() => () => {}}
      verbosity={props.verbosity}
      class="min-h-0 flex-1"
    />
  );
}
