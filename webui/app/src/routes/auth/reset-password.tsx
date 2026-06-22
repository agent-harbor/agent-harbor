/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Password Reset Page (thin route shell).
 *
 * Gates on the `auth` platform capability (UpgradeCTA in local mode) and, in
 * commercial mode, renders the real `ResetPasswordPage` from the platform
 * submodule via the `@agent-harbor/platform-contract/auth` seam. The page picks
 * request- vs confirm-mode from the `?token=` query param the shell exposes.
 */

import { Title } from '@solidjs/meta';
import { useNavigate, useSearchParams } from '@solidjs/router';
import { ResetPasswordPage } from '@agent-harbor/platform-contract/auth';
import { apiClient } from '~/lib/api';
import { PlatformOnly } from '~/components/platform/PlatformOnly';

function ResetPasswordForm() {
  const navigate = useNavigate();
  const [searchParams] = useSearchParams();
  const getParam = (key: string) => {
    const v = searchParams[key];
    return typeof v === 'string' ? v : undefined;
  };
  return <ResetPasswordPage api={apiClient} navigate={navigate} getParam={getParam} />;
}

export default function ResetPasswordRoute() {
  return (
    <>
      <Title>Password Reset - Agent Harbor</Title>
      <PlatformOnly feature="auth" featureLabel="Authentication">
        <ResetPasswordForm />
      </PlatformOnly>
    </>
  );
}
