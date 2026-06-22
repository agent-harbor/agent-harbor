/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Accept Invitation Page (thin route shell).
 *
 * Gates on the `auth` platform capability (UpgradeCTA in local mode). In
 * commercial mode it renders the real `InviteAcceptPage`, supplying the
 * invitation token from the route path (`/auth/invite/:token`) and the
 * cookie-session-aware apiClient. Accepting calls
 * `POST /api/v1/auth/invite/:token/accept`.
 */

import { Title } from '@solidjs/meta';
import { useNavigate, useParams } from '@solidjs/router';
import { InviteAcceptPage } from '@agent-harbor/platform-contract/auth';
import { apiClient } from '~/lib/api';
import { PlatformOnly } from '~/components/platform/PlatformOnly';

function AcceptInviteContent() {
  const navigate = useNavigate();
  const params = useParams();
  const getParam = (key: string) => (key === 'token' ? params['token'] : undefined);
  return <InviteAcceptPage api={apiClient} navigate={navigate} getParam={getParam} />;
}

export default function AcceptInviteRoute() {
  return (
    <>
      <Title>Accept Invitation - Agent Harbor</Title>
      <PlatformOnly feature="auth" featureLabel="Authentication">
        <AcceptInviteContent />
      </PlatformOnly>
    </>
  );
}
