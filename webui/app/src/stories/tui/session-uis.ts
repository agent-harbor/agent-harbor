/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The UIs a TUI/Sessions story can play (the `tuiUi` toolbar global,
 * WTA-AREQ16).
 */

export const SESSION_UIS = [
  { value: 'native', title: 'Agent TUI (interactive)' },
  { value: 'native-print', title: 'Agent (non-interactive)' },
  { value: 'ah-activity', title: 'Agent Harbor: Activity' },
  { value: 'ah-native', title: 'Agent Harbor: native view' },
] as const;
export type SessionUi = (typeof SESSION_UIS)[number]['value'];
