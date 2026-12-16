/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Accept Invitation Page.
 *
 * Gates on the `auth` platform capability (UpgradeCTA in local mode). In
 * commercial mode it takes the invitation token from the route path
 * (`/auth/invite/:token`) and draws the shared `InviteAcceptView` in the
 * sign-in family's `SignInShell`. Accepting calls
 * `POST /api/v1/auth/invite/:token/accept` through the auth viewmodel with the
 * cookie-session-aware apiClient; a user without an account is offered sign-up,
 * which round-trips back to this page. Switching to the invited account signs
 * out and loads the sign-in page afresh (a full load, so the app holds nothing
 * of the account it left), which returns here with the token.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { useNavigate, useParams } from '@solidjs/router';

import { InviteAcceptPageView } from '../../../pages/auth/InviteAcceptPageView';
import { createInviteAcceptPageVM } from '../../../pages/auth/invite-accept-page-vm';
import { useAuthPageServices } from '../../../pages/auth/services-context';

export default function AcceptInviteRoute() {
  const navigate = useNavigate();
  const params = useParams();
  const vm = createInviteAcceptPageVM(
    useAuthPageServices(),
    () => params['token'] ?? '',
    (path, options) => navigate(path, options),
    path => window.location.replace(path),
  );
  return (
    <>
      <Title>{format(t`Accept invitation - Agent Harbor`)}</Title>
      <InviteAcceptPageView vm={vm} />
    </>
  );
}
