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
 * owns only the host wiring — the account calls (`useAuthPageServices`, the
 * cookie-session-aware `apiClient` live), the router `navigate` and the query
 * accessor; the page is pages/auth/AuthFormPageView, and all
 * form/state/transport logic lives in the platform page + viewmodel. The
 * platform submodule's stories import this module's default export.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { useNavigate, useSearchParams } from '@solidjs/router';

import { resyncAccountTheme } from '~/contexts/ThemeContext';
import { resolvePostLoginTarget } from '~/lib/auth-redirect';
import { AuthFormPageView } from '~/pages/auth/AuthFormPageView';
import { createAuthFormPageVM } from '~/pages/auth/auth-form-page-vm';
import { useAuthPageServices } from '~/pages/auth/services-context';

export default function LoginRoute() {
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
  const vm = createAuthFormPageVM(useAuthPageServices(), {
    kind: 'login',
    // Signing in is a navigation inside the app, not a load: read the account's
    // theme again, so the one chosen on another surface is shown (Themes.md
    // THM-8b).
    navigate: (path, options) => {
      void resyncAccountTheme();
      navigate(resolvePostLoginTarget(path, getParam('next')), options);
    },
    getParam,
  });
  return (
    <>
      <Title>{format(t`Sign In - Agent Harbor`)}</Title>
      <AuthFormPageView vm={vm} />
    </>
  );
}
