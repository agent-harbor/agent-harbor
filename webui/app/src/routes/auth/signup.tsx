/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Sign Up Page (thin route shell).
 *
 * Gates on the `auth` platform capability (UpgradeCTA in local mode) and, in
 * commercial mode, renders the real `SignupPage` from the platform submodule via
 * the `@agent-harbor/platform-contract/auth` seam. The shell injects the
 * apiClient, router navigate, and query accessor.
 */

import { Title } from '@solidjs/meta';
import { useNavigate, useSearchParams } from '@solidjs/router';
import { SignupPage } from '@agent-harbor/platform-contract/auth';
import { apiClient } from '~/lib/api';
import { PlatformOnly } from '~/components/platform/PlatformOnly';

function SignUpForm() {
  const navigate = useNavigate();
  const [searchParams] = useSearchParams();
  const getParam = (key: string) => {
    const v = searchParams[key];
    return typeof v === 'string' ? v : undefined;
  };
  return <SignupPage api={apiClient} navigate={navigate} getParam={getParam} />;
}

export default function SignUpRoute() {
  return (
    <>
      <Title>Sign Up - Agent Harbor</Title>
      <PlatformOnly feature="auth" featureLabel="Authentication">
        <SignUpForm />
      </PlatformOnly>
    </>
  );
}
