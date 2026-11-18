/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */
import { useLocation, type RouteSectionProps } from '@solidjs/router';
import { Show } from 'solid-js';

import { Navbar } from '../components/layout/Navbar';
import { InboxNavigation } from '../components/common/InboxNavigation';
import { AppFrame } from '../components/layout/AppFrame';
import { FullScreenExit } from '../components/home/FullScreenExit';
import { DASHBOARD_PATH, HOME_PATH } from '../pages/home/config';
import { HostedAuthGate } from '../components/platform/HostedAuthGate';
import { InboxProvider } from '../contexts/InboxContext';
import { apiClient } from '../lib/api';
import { createWorkspaceAndApplyTemplate } from '../viewmodel/workspace-template-submit';
import type {
  LoadTemplates,
  SubmitWorkspaceTemplate,
} from '../viewmodel/workspace-template-picker-vm';

/** The template catalog: `GET /api/v1/extensions?category=workspace-template`. */
const loadTemplates: LoadTemplates = () => apiClient.listWorkspaceTemplates();

/**
 * Submitting the New Workspace dialog creates the workspace record
 * (`POST /api/v1/workspaces`) and asks the server to apply the template to it
 * (`POST /api/v1/workspaces/{id}/template`). The server applies only to a
 * checkout it hosts, so a refusal is reported with the CLI command instead
 * (see `createWorkspaceAndApplyTemplate`).
 */
const submitTemplate: SubmitWorkspaceTemplate = request =>
  createWorkspaceAndApplyTemplate(apiClient, request);

/**
 * The task details page carries its own top bar (the menu, the priority light,
 * the single breadcrumb, the inbox), so the global navbar is not rendered above
 * it (TDP-AREQ2): two bars with two breadcrumb trails said the same thing
 * twice. `/tasks/<id>` only; `/tasks` and other paths keep the navbar.
 */
const hasOwnTopBar = (pathname: string) =>
  /^\/tasks\/[^/]+/.test(pathname) ||
  // The home and Manager conversation pages share the task page's top bar.
  pathname === HOME_PATH ||
  /^\/c\/[^/]+/.test(pathname);

export default function AppLayout(props: RouteSectionProps) {
  const location = useLocation();
  return (
    <HostedAuthGate>
      <InboxProvider>
        <AppFrame
          navbar={
            <Show when={!hasOwnTopBar(location.pathname)}>
              <Navbar
                inputRequired={<InboxNavigation />}
                templatePicker={{ loadTemplates, onSubmit: submitTemplate }}
              />
            </Show>
          }
        >
          {props.children}
          {/* WHOME-AREQ3: the dashboard is the home sidebar's full-screen mode. */}
          <Show when={location.pathname === DASHBOARD_PATH}>
            <FullScreenExit />
          </Show>
        </AppFrame>
      </InboxProvider>
    </HostedAuthGate>
  );
}
