/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { DraftCreate } from './api';

/**
 * Build the incomplete draft used when a user starts without choosing a
 * repository. Keeping this request in one place prevents the durable create
 * path and the synthetic empty-state card from presenting different defaults.
 */
export const createRepositoryFreeDraft = (): DraftCreate => ({
  prompt: '',
  repo: { mode: 'none' },
  agents: [],
  runtime: { type: 'local' },
  delivery: { mode: 'patch' },
});
