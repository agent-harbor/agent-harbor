/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Portal Support Page
 *
 * Allows tenants to submit support tickets.
 * Provides a form for describing issues and selecting priority.
 */

import { Title } from '@solidjs/meta';
import { SupportTicketForm } from '~/components/portal';

export default function PortalSupportPage() {
  return (
    <>
      <Title>Support - Agent Harbor Portal</Title>
      <SupportTicketForm />
    </>
  );
}
