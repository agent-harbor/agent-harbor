/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Password Reset Page (thin route shell).
 *
 * Gates on the `auth` platform capability (UpgradeCTA in local mode) and, in
 * commercial mode, renders the real `ResetPasswordPage` from the platform
 * submodule via the `@agent-harbor/platform-contract/auth` seam
 * (pages/auth/AuthFormPageView). The page picks request- vs confirm-mode from
 * the `?token=` query param the shell exposes. The platform submodule's
 * stories import this module's default export.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { useNavigate, useSearchParams } from '@solidjs/router';

import { AuthFormPageView } from '~/pages/auth/AuthFormPageView';
import { createAuthFormPageVM } from '~/pages/auth/auth-form-page-vm';
import { useAuthPageServices } from '~/pages/auth/services-context';

export default function ResetPasswordRoute() {
  const navigate = useNavigate();
  const [searchParams] = useSearchParams();
  const getParam = (key: string) => {
    const v = searchParams[key];
    return typeof v === 'string' ? v : undefined;
  };
  const vm = createAuthFormPageVM(useAuthPageServices(), {
    kind: 'reset-password',
    navigate: (path, options) => navigate(path, options),
    getParam,
  });
  return (
    <>
      <Title>{format(t`Password Reset - Agent Harbor`)}</Title>
      <AuthFormPageView vm={vm} />
    </>
  );
}
