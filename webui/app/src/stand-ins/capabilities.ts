/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The platform capabilities the stand-ins and stories run under: one place,
 * so every story of a mode shows the same menu and the same features.
 */

import type { PlatformCapabilities } from '../contexts/PlatformContext';

/** A single-user local server: no sign-in, billing, teams or managed executors. */
export const LOCAL_CAPABILITIES: PlatformCapabilities = {
  mode: 'local',
  auth: false,
  billing: false,
  teams: false,
  managedExecutors: false,
  pdfExport: false,
};

/**
 * The hosted platform with every commercial capability on, as a tenant or
 * operator of the platform sees it: what `GET /api/v1/platform/capabilities`
 * answers there, so the auth pages take their commercial rendering path and
 * the Portal and Admin areas show every section.
 */
export const HOSTED_CAPABILITIES: PlatformCapabilities = {
  mode: 'hosted',
  auth: true,
  billing: true,
  teams: true,
  managedExecutors: true,
  byoExecutors: true,
  orgAccess: true,
  pdfExport: true,
  commercialAnalytics: true,
  promptFeed: true,
  sessionSharingPolicy: true,
  thirdPartyGrants: true,
  experimentalPlugins: true,
};
