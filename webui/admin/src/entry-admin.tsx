/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Client entry for the SEPARATE admin-plane artifact (M12).
 *
 * This file is the root of a DISTINCT build from the tenant WebUI. It mounts the
 * admin app (router over the commercial admin pages) into `#admin-root`. It is
 * built by `scripts/webui-admin-build.sh` into `webui/admin/dist`, with the
 * `AH_ADMIN_PLANE` define set to `true`, so the produced bundle is verifiably
 * the admin artifact and not the tenant WebUI.
 *
 * The admin pages call the operator-audience-gated `/admin/*` backend; the
 * operator bearer token is attached by `adminApiClient` from the admin-origin
 * session (NOT the tenant `__Host-ah_session` cookie, which the backend rejects).
 */

import { render } from 'solid-js/web';
import { AdminApp } from './AdminApp';

const root = document.getElementById('admin-root');
if (root) {
  render(() => <AdminApp />, root);
}
