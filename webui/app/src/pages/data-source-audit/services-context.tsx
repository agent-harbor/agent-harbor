/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the data-source audit page's services (WTA-AREQ4): the live set
 * unless a provider (a test, a story) supplies others.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveDataSourceAuditPageServices } from './live-services';
import type { DataSourceAuditPageServices } from './services';

const DataSourceAuditPageServicesContext = createContext<DataSourceAuditPageServices>();

export function DataSourceAuditPageServicesProvider(props: {
  services: DataSourceAuditPageServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <DataSourceAuditPageServicesContext.Provider value={props.services}>
      {props.children}
    </DataSourceAuditPageServicesContext.Provider>
  );
}

export function useDataSourceAuditPageServices(): DataSourceAuditPageServices {
  return useContext(DataSourceAuditPageServicesContext) ?? createLiveDataSourceAuditPageServices();
}
