/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Re-export — production AgentAvatar lives in components/task-details/.
 * The Manager-Followup prototype stories continue to import from this
 * path to minimise their churn.
 */

export { AgentAvatar, default } from '~/components/task-details/AgentAvatar';
export type { AgentAvatarProps } from '~/components/task-details/AgentAvatar';
