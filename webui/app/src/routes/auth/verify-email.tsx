/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Email Verification Page (thin route shell).
 *
 * Gates on the `auth` platform capability (UpgradeCTA in local mode). In
 * commercial mode it renders the real `VerifyEmailPage`, which reads the token
 * from `?token=` and calls `GET /api/v1/auth/verify-email/:token` on mount. The
 * verification fetch therefore only fires when auth is enabled.
 */

import { Title } from '@solidjs/meta';
import { useNavigate, useSearchParams } from '@solidjs/router';
import { VerifyEmailPage } from '@agent-harbor/platform-contract/auth';
import { apiClient } from '~/lib/api';
import { PlatformOnly } from '~/components/platform/PlatformOnly';

function VerifyEmailContent() {
  const navigate = useNavigate();
  const [searchParams] = useSearchParams();
  const getParam = (key: string) => {
    const v = searchParams[key];
    return typeof v === 'string' ? v : undefined;
  };
  return <VerifyEmailPage api={apiClient} navigate={navigate} getParam={getParam} />;
}

export default function VerifyEmailRoute() {
  return (
    <>
      <Title>Email Verification - Agent Harbor</Title>
      <PlatformOnly feature="auth" featureLabel="Authentication">
        <VerifyEmailContent />
      </PlatformOnly>
    </>
  );
}
