/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the account limits page's services (WTA-AREQ4): the live set
 * unless a provider (a test, a story) supplies others.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveAccountLimitsPageServices } from './live-services';
import type { AccountLimitsPageServices } from './services';

const AccountLimitsPageServicesContext = createContext<AccountLimitsPageServices>();

export function AccountLimitsPageServicesProvider(props: {
  services: AccountLimitsPageServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <AccountLimitsPageServicesContext.Provider value={props.services}>
      {props.children}
    </AccountLimitsPageServicesContext.Provider>
  );
}

export function useAccountLimitsPageServices(): AccountLimitsPageServices {
  return useContext(AccountLimitsPageServicesContext) ?? createLiveAccountLimitsPageServices();
}
