/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The hosted account forms' page ViewModel (`/auth/login`, `/auth/signup`,
 * `/auth/reset-password`; WTA-AREQ4): what the platform's form is handed.
 * The forms themselves (fields, validation, submission) are the commercial
 * components behind the `@agent-harbor/platform-contract/auth` seam; this
 * page supplies their account calls, the route's navigation (sign-in's
 * returns the viewer to where they were denied) and the link's parameters.
 */

import type { AuthPageProps } from '@agent-harbor/platform-contract/auth';

import type { AuthPageServices } from './services';

export type AuthFormKind = 'login' | 'signup' | 'reset-password';

export interface AuthFormPageVM {
  kind: AuthFormKind;
  form: Pick<AuthPageProps, 'api' | 'navigate' | 'getParam'>;
}

export function createAuthFormPageVM(
  services: Pick<AuthPageServices, 'api'>,
  options: {
    kind: AuthFormKind;
    navigate: AuthPageProps['navigate'];
    getParam: (key: string) => string | undefined;
  },
): AuthFormPageVM {
  return {
    kind: options.kind,
    form: { api: services.api, navigate: options.navigate, getParam: options.getParam },
  };
}
