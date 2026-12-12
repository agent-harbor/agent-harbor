/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The priority light's view model (specs/WebUI-Task-Details-Page.md,
 * TDP-AREQ5): how a session's priority is drawn in the task details top bar.
 * Three upward chevrons are always drawn and the lit ones show the level, so
 * the light reads at a glance: urgent three, high two, normal one, low none.
 *
 * Pure TypeScript with no framework imports, like the other view models. The
 * level names and their order are the REST contract's
 * (`SESSION_PRIORITIES`); the keys are the inbox's shortcuts (1 to 4).
 */

import type { SessionPriority } from '@agent-harbor/rest-client';
import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';

export type PriorityLightTone = 'urgent' | 'high' | 'normal' | 'low';

export interface PriorityLight {
  level: SessionPriority;
  /** How many of the `total` chevrons are lit. */
  lit: number;
  total: number;
  tone: PriorityLightTone;
  /** The accessible name of the light: "Priority: high". */
  label: string;
}

const CHEVRONS = 3;

const LIT: Record<SessionPriority, number> = { urgent: 3, high: 2, normal: 1, low: 0 };

/** The light's accessible name per level, one whole message each so no level word is composed in. */
const LABEL: Record<SessionPriority, Msg> = {
  urgent: t({ comment: "The priority light's accessible name" })`Priority: urgent`,
  high: t({ comment: "The priority light's accessible name" })`Priority: high`,
  normal: t({ comment: "The priority light's accessible name" })`Priority: normal`,
  low: t({ comment: "The priority light's accessible name" })`Priority: low`,
};

/** The priority menu's entry per level. */
const LEVEL_NAME: Record<SessionPriority, Msg> = {
  urgent: t({ ctx: 'priority', comment: 'A priority level in the priority menu' })`Urgent`,
  high: t({ ctx: 'priority', comment: 'A priority level in the priority menu' })`High`,
  normal: t({ ctx: 'priority', comment: 'A priority level in the priority menu' })`Normal`,
  low: t({ ctx: 'priority', comment: 'A priority level in the priority menu' })`Low`,
};

/** The light for `level`; a session without one is `normal`. */
export function priorityLight(level: SessionPriority | undefined): PriorityLight {
  const resolved: SessionPriority = level ?? 'normal';
  return {
    level: resolved,
    lit: LIT[resolved],
    total: CHEVRONS,
    tone: resolved,
    label: format(LABEL[resolved]),
  };
}

export interface PriorityLightLevel {
  level: SessionPriority;
  /** The menu entry's English text; the UI shows `priorityLevelName(level)`. */
  name: string;
  /** The inbox's keyboard shortcut for this level. */
  key: string;
}

/** The menu's entries, most urgent first. */
export const PRIORITY_LIGHT_LEVELS: readonly PriorityLightLevel[] = [
  { level: 'urgent', name: 'Urgent', key: '1' },
  { level: 'high', name: 'High', key: '2' },
  { level: 'normal', name: 'Normal', key: '3' },
  { level: 'low', name: 'Low', key: '4' },
];

/** The menu entry's text for `level`, in the current locale. */
export function priorityLevelName(level: SessionPriority): string {
  return format(LEVEL_NAME[level]);
}
