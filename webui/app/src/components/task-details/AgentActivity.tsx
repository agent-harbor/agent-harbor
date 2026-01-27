/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AgentActivity -- Connected wrapper component.
 *
 * This component reads mock event data (or, in future, context/SSE data),
 * constructs an AgentActivityVM, and delegates all rendering to the pure
 * AgentActivityView component.
 *
 * Consumers import `AgentActivity` with no props. This is a drop-in
 * replacement for the original monolithic component.
 */

import { createMemo } from 'solid-js';

import { mockAgentEvents } from './mock-data';
import { AgentActivityView } from './AgentActivityView';
import { AgentActivityVM } from '../../viewmodel/agent-activity-vm';
import type { AgentEvent } from '../../viewmodel/agent-activity-vm';

/**
 * Connected AgentActivity wrapper.
 *
 * Reads mock event data, constructs an AgentActivityVM, and passes the
 * resulting view props to AgentActivityView.
 */
export const AgentActivity = () => {
  // Cast the mock data to the AgentEvent type expected by the VM.
  // The mock data uses the same shape (timestamp, type, content, lastLine).
  const events = mockAgentEvents as AgentEvent[];

  const viewProps = createMemo(() => {
    const vm = new AgentActivityVM({ events });
    return vm.viewProps;
  });

  return <AgentActivityView {...viewProps()} />;
};
