/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The `/changes` page's ViewModel (RS-AREQ9..RS-AREQ14): the sidebar's scope
 * from the URL — `?scope=manager` (the default) for the Manager conversation,
 * `?scope=branch&session=<id>` for a branch session — and opening a session.
 */

import type { ChangesApi, ChangesScope } from '../../components/changes-sidebar/changes-api';
import type { ChangesPageServices } from './services';

export interface ChangesPageVM {
  api: ChangesApi;
  scope: () => ChangesScope;
  openSession: (sessionId: string) => void;
}

export function createChangesPageVM(services: ChangesPageServices): ChangesPageVM {
  return {
    api: services.api,
    scope: () => {
      const query = services.query();
      return query.scope === 'branch'
        ? { kind: 'branch', sessionId: query.session ?? 'ux-changes' }
        : { kind: 'manager' };
    },
    openSession: id => services.navigate(`/tasks/${encodeURIComponent(id)}`),
  };
}
