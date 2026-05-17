/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

export const AGENT_HARBOR_SIDEBAR_FOCUS_COMMAND = 'agentHarbor.sidebar.focus';
export const AGENT_HARBOR_VIEW_CONTAINER_COMMAND = 'workbench.view.extension.agentHarbor';

export function sidebarFocusCommandSequence(): readonly string[] {
  return [AGENT_HARBOR_VIEW_CONTAINER_COMMAND];
}
