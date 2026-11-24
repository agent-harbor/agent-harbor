/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the `/changes` page's ViewModel may reach (WTA-AREQ3, WTA-AREQ10): the
 * changes API the sidebar reads, the scope the URL names, and navigation.
 */

import type { ChangesApi } from '../../components/changes-sidebar/changes-api';

export interface ChangesPageServices {
  api: ChangesApi;
  /** The URL's `?scope=` and `?session=`. */
  query: () => { scope?: string | undefined; session?: string | undefined };
  navigate: (path: string) => void;
}
