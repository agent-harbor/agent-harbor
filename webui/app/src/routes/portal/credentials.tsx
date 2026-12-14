/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Portal Credentials & Sessions page (Credential-Automation M13).
 *
 * Mounts the CredentialsManager against the M12 local-credentials REST API:
 * per-executor health/urgency/expiry (never plaintext), Refresh-now / Verify /
 * Rotate / Share / Delete / Use-reset, 2FA factor enrollment, and browser
 * session capture/migrate/re-login.
 *
 * The read routes of `/api/v1/credentials` are SDS5 data endpoints of the
 * `account-limits` source (`specs/Sensitive-Data-Sources.md`), because they
 * serve the registry's account names, expiry and limit summaries
 * (Account-Limits-Dashboard AL7). A `401 data-auth-required` therefore shows
 * the sign-in notice naming `ah webui --open`, as the Account limits page
 * does, never an empty list that reads as "no accounts".
 *
 * The page is pages/credentials/CredentialsPageView over
 * createCredentialsPageVM; the route supplies its services
 * (`useCredentialsPageServices`).
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { CredentialsPageView } from '~/pages/credentials/CredentialsPageView';
import { createCredentialsPageVM } from '~/pages/credentials/credentials-page-vm';
import { useCredentialsPageServices } from '~/pages/credentials/services-context';

export default function PortalCredentialsPage() {
  const vm = createCredentialsPageVM(useCredentialsPageServices());
  return (
    <>
      <Title>{format(t`Credentials - Agent Harbor Portal`)}</Title>
      <CredentialsPageView vm={vm} />
    </>
  );
}
