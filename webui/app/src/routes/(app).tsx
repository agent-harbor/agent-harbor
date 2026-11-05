/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */
import { useLocation, type RouteSectionProps } from '@solidjs/router';
import { Show } from 'solid-js';

import { Navbar } from '../components/layout/Navbar';
import { InboxNavigation } from '../components/common/InboxNavigation';
import { Footer } from '../components/layout/Footer';
import { HostedAuthGate } from '../components/platform/HostedAuthGate';
import { InboxProvider } from '../contexts/InboxContext';
import { apiClient } from '../lib/api';
import type {
  LoadTemplates,
  SubmitWorkspaceTemplate,
} from '../viewmodel/workspace-template-picker-vm';

/** The template catalog: `GET /api/v1/extensions?category=workspace-template`. */
const loadTemplates: LoadTemplates = () => apiClient.listWorkspaceTemplates();

/**
 * Submitting the New Workspace dialog creates the workspace record
 * (`POST /api/v1/workspaces`, name only). Applying the template — writing
 * `.agents/workspace.toml`, the directory skeleton and the schedules — is
 * `ah workspace init --template`, which works on a checkout; no server
 * endpoint applies a template, so the dialog hands the operator that exact
 * command instead of pretending the server did it.
 */
const submitTemplate: SubmitWorkspaceTemplate = async request => {
  const workspace = await apiClient.createWorkspace({ name: request.name });
  return {
    workspaceId: workspace.id,
    notice: `Workspace "${workspace.name}" (${workspace.id}) was created. The ${request.template} template is applied from a checkout by the CLI; the server does not apply templates.`,
  };
};

/**
 * The task details page carries its own top bar (the menu, the priority light,
 * the single breadcrumb, the inbox), so the global navbar is not rendered above
 * it (TDP-AREQ2): two bars with two breadcrumb trails said the same thing
 * twice. `/tasks/<id>` only; `/tasks` and other paths keep the navbar.
 */
const hasOwnTopBar = (pathname: string) => /^\/tasks\/[^/]+/.test(pathname);

export default function AppLayout(props: RouteSectionProps) {
  const location = useLocation();
  return (
    <HostedAuthGate>
      <InboxProvider>
        <div class="flex h-screen flex-col bg-surface-page">
          <Show when={!hasOwnTopBar(location.pathname)}>
            <Navbar
              inputRequired={<InboxNavigation />}
              templatePicker={{ loadTemplates, onSubmit: submitTemplate }}
            />
          </Show>
          <main id="main" class="flex-1 overflow-hidden">
            {props.children}
          </main>
          <Footer />
        </div>
      </InboxProvider>
    </HostedAuthGate>
  );
}
