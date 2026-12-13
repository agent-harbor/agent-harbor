/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Email Verification Page.
 *
 * Gates on the `auth` platform capability (UpgradeCTA in local mode). In
 * commercial mode it reads the token from `?token=`, calls
 * `GET /api/v1/auth/verify-email/:token` on mount (through the auth
 * viewmodel), and draws the shared `VerifyEmailView` in the sign-in family's
 * `SignInShell`. The verification fetch therefore only fires when auth is
 * enabled.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { useSearchParams } from '@solidjs/router';

import { VerifyEmailPageView } from '../../pages/auth/VerifyEmailPageView';
import { useAuthPageServices } from '../../pages/auth/services-context';
import { createVerifyEmailPageVM } from '../../pages/auth/verify-email-page-vm';

export default function VerifyEmailRoute() {
  const [searchParams] = useSearchParams();
  const vm = createVerifyEmailPageVM(useAuthPageServices(), () =>
    typeof searchParams['token'] === 'string' ? searchParams['token'] : '',
  );
  return (
    <>
      <Title>{format(t`Verify your email - Agent Harbor`)}</Title>
      <VerifyEmailPageView vm={vm} />
    </>
  );
}
