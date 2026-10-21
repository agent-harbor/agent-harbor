/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Sign In Page (thin route shell).
 *
 * Authentication is a platform feature, so this route gates on the `auth`
 * capability: in local/OSS mode it renders the UpgradeCTA, and in commercial
 * mode it renders the real `LoginPage` from the platform submodule (resolved via
 * the always-present `@agent-harbor/platform-contract/auth` seam). The shell
 * owns only the host wiring — it injects the cookie-session-aware `apiClient`,
 * the router `navigate`, and the query accessor; all form/state/transport logic
 * lives in the platform page + viewmodel.
 */

import { Title } from '@solidjs/meta';
import { useNavigate, useSearchParams } from '@solidjs/router';
import { LoginPage } from '@agent-harbor/platform-contract/auth';
import { apiClient } from '~/lib/api';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import { resolvePostLoginTarget } from '~/lib/auth-redirect';

function LoginForm() {
  const navigate = useNavigate();
  const [searchParams] = useSearchParams();
  const getParam = (key: string) => {
    const v = searchParams[key];
    return typeof v === 'string' ? v : undefined;
  };
  // Return the viewer to wherever they were denied. The redirect that sent them
  // here records it in `next`; `resolvePostLoginTarget` applies it only to the
  // page's plain dashboard default (so the invite flow keeps priority) and only
  // when it names a same-document path (so `next` cannot become an open
  // redirect).
  const navigateAfterLogin = (path: string, options?: { replace?: boolean }) =>
    navigate(resolvePostLoginTarget(path, getParam('next')), options);
  return <LoginPage api={apiClient} navigate={navigateAfterLogin} getParam={getParam} />;
}

export default function LoginRoute() {
  return (
    <>
      <Title>Sign In - Agent Harbor</Title>
      <PlatformOnly feature="auth" featureLabel="Authentication">
        <LoginForm />
      </PlatformOnly>
    </>
  );
}
