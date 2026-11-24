/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The `/changes` page's live changes API (`changes-client.ts`); the route adds
 * its router adapters.
 */

import type { ChangesApi } from '../../components/changes-sidebar/changes-api';
import { createLiveChangesApi } from '../../components/changes-sidebar/changes-client';

export function createLiveChangesPageApi(): ChangesApi {
  return createLiveChangesApi();
}
