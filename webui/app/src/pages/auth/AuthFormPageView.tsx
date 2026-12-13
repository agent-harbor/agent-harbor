/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The hosted account form pages: sign-in (`/auth/login`), sign-up
 * (`/auth/signup`) and password reset (`/auth/reset-password`). Each needs
 * the platform's `auth` capability (in local or open-source mode, the upgrade
 * card) and is the platform's form through the
 * `@agent-harbor/platform-contract/auth` seam (without the platform
 * submodule, the contract's notice).
 */

import { Match, Switch, type JSX } from 'solid-js';
import { LoginPage, ResetPasswordPage, SignupPage } from '@agent-harbor/platform-contract/auth';

import { format, t } from '@agent-harbor/webui-shared/l10n';
import { PlatformOnly } from '../../components/platform/PlatformOnly';
import type { AuthFormPageVM } from './auth-form-page-vm';

export function AuthFormPageView(props: { vm: AuthFormPageVM }): JSX.Element {
  return (
    <PlatformOnly feature="auth" featureLabel={format(t`Authentication`)}>
      <Switch>
        <Match when={props.vm.kind === 'login'}>
          <LoginPage {...props.vm.form} />
        </Match>
        <Match when={props.vm.kind === 'signup'}>
          <SignupPage {...props.vm.form} />
        </Match>
        <Match when={props.vm.kind === 'reset-password'}>
          <ResetPasswordPage {...props.vm.form} />
        </Match>
      </Switch>
    </PlatformOnly>
  );
}
